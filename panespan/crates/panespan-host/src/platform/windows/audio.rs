#![allow(dead_code)]
use crate::platform::audio::{Backend, Error, PcmBlock, SourceId, StartPermit, MAX_FRAMES};
use std::{
    marker::PhantomData,
    mem::{size_of, ManuallyDrop},
    rc::Rc,
    sync::{mpsc, Arc},
};
use windows::core::{implement, AgileReference, Interface, Ref, HRESULT};
use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::{
    Foundation::*,
    Media::Audio::*,
    System::{
        Com::StructuredStorage::*, Com::*, SystemInformation::OSVERSIONINFOW, Threading::*,
        Variant::VT_BLOB,
    },
};

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
struct Com;
impl Drop for Com {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}

struct ActivationBlob {
    _params: Box<AUDIOCLIENT_ACTIVATION_PARAMS>,
    variant: PROPVARIANT,
}

unsafe impl Send for ActivationBlob {}
unsafe impl Sync for ActivationBlob {}
impl ActivationBlob {
    fn new(pid: u32) -> Self {
        let mut params = Box::new(AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                },
            },
        });
        let variant = PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_BLOB,
                    Anonymous: PROPVARIANT_0_0_0 {
                        blob: BLOB {
                            cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                            pBlobData: (&mut *params as *mut AUDIOCLIENT_ACTIVATION_PARAMS).cast(),
                        },
                    },
                    ..Default::default()
                }),
            },
        };
        Self {
            _params: params,
            variant,
        }
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Completion {
    tx: mpsc::SyncSender<Result<AgileReference<IAudioClient>, Error>>,
    _blob: Arc<ActivationBlob>,
}
impl IActivateAudioInterfaceCompletionHandler_Impl for Completion_Impl {
    fn ActivateCompleted(
        &self,
        operation: Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        let result = (|| {
            let mut hr = HRESULT(0);
            let mut unknown = None;
            unsafe {
                operation
                    .as_ref()
                    .ok_or(Error::Activation)?
                    .GetActivateResult(&mut hr, &mut unknown)
            }
            .map_err(|_| Error::Activation)?;
            hr.ok().map_err(|_| Error::Activation)?;
            let client = unknown
                .ok_or(Error::Activation)?
                .cast::<IAudioClient>()
                .map_err(|_| Error::Activation)?;
            AgileReference::new(&client).map_err(|_| Error::Activation)
        })();

        let _ = self.tx.try_send(result);
        Ok(())
    }
}

pub(super) fn prepare(
    pid: u32,
    admitted: Box<dyn Fn() -> bool>,
) -> Result<Box<dyn Backend>, Error> {
    if pid == 0 || pid == unsafe { GetCurrentProcessId() } || !admitted() {
        return Err(Error::WrongSource);
    }
    let process = Handle(
        unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                false,
                pid,
            )
        }
        .map_err(|_| Error::TargetLost)?,
    );
    let created = creation(process.0)?;
    let backend = ProcessAudio {
        id: SourceId::new(pid, created),
        process: Some(process),
        consent: None,
        admitted,
        operation: None,
        receiver: None,
        client: None,
        capture: None,
        event: None,
        started: false,
        com: None,
        _thread: PhantomData,
    };
    if !backend.live() {
        return Err(Error::TargetLost);
    }
    Ok(Box::new(backend))
}
fn creation(process: HANDLE) -> Result<u64, Error> {
    let (mut c, mut e, mut k, mut u) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    unsafe { GetProcessTimes(process, &mut c, &mut e, &mut k, &mut u) }
        .map_err(|_| Error::TargetLost)?;
    Ok((u64::from(c.dwHighDateTime) << 32) | u64::from(c.dwLowDateTime))
}
struct ProcessAudio {
    id: SourceId,
    process: Option<Handle>,
    consent: Option<Arc<std::sync::atomic::AtomicBool>>,
    admitted: Box<dyn Fn() -> bool>,
    operation: Option<IActivateAudioInterfaceAsyncOperation>,
    receiver: Option<mpsc::Receiver<Result<AgileReference<IAudioClient>, Error>>>,
    client: Option<IAudioClient>,
    capture: Option<IAudioCaptureClient>,
    event: Option<Handle>,
    started: bool,
    com: Option<Com>,
    _thread: PhantomData<Rc<()>>,
}
impl ProcessAudio {
    fn finish_activation(&mut self, client: IAudioClient) -> Result<(), Error> {
        if !self.live() {
            return Err(Error::TargetLost);
        }
        self.client = Some(client);
        let c = self.client.as_ref().unwrap();

        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 2,
            nSamplesPerSec: 48000,
            nAvgBytesPerSec: 192000,
            nBlockAlign: 4,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        unsafe {
            c.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK
                    | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
                200_000,
                0,
                &format,
                None,
            )
        }
        .map_err(|_| Error::Format)?;
        self.event = Some(Handle(
            unsafe { CreateEventW(None, false, false, None) }.map_err(|_| Error::Activation)?,
        ));
        unsafe { c.SetEventHandle(self.event.as_ref().unwrap().0) }
            .map_err(|_| Error::Activation)?;
        self.capture =
            Some(unsafe { c.GetService::<IAudioCaptureClient>() }.map_err(|_| Error::Activation)?);
        if !self.live() {
            return Err(Error::TargetLost);
        }
        unsafe { self.client.as_ref().unwrap().Start() }.map_err(|_| Error::Activation)?;
        self.started = true;
        if !self.live() {
            return Err(Error::TargetLost);
        }
        Ok(())
    }
}
impl Backend for ProcessAudio {
    fn clock(&self) -> Result<crate::platform::audio_time::ClockSample, Error> {
        use windows::Win32::System::Performance::{
            QueryPerformanceCounter, QueryPerformanceFrequency,
        };
        let (mut before, mut after, mut frequency) = (0, 0, 0);
        unsafe { QueryPerformanceFrequency(&mut frequency) }.map_err(|_| Error::Clock)?;
        unsafe { QueryPerformanceCounter(&mut before) }.map_err(|_| Error::Clock)?;
        let utc = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| Error::Clock)?;
        unsafe { QueryPerformanceCounter(&mut after) }.map_err(|_| Error::Clock)?;
        let units = u64::try_from(utc.as_nanos() / 100).map_err(|_| Error::Clock)?;
        crate::platform::audio_time::ClockSample::bracket(before, after, frequency, units)
            .map_err(|_| Error::Clock)
    }

    fn source(&self) -> SourceId {
        self.id.clone()
    }
    fn live(&self) -> bool {
        let Some(process) = &self.process else {
            return false;
        };
        !self
            .consent
            .as_ref()
            .is_some_and(|c| !c.load(std::sync::atomic::Ordering::SeqCst))
            && (self.admitted)()
            && unsafe { WaitForSingleObject(process.0, 0) } == WAIT_TIMEOUT
            && unsafe { GetProcessId(process.0) } == self.id.pid
            && creation(process.0) == Ok(self.id.created)
    }
    fn begin(&mut self, permit: &StartPermit) -> Result<(), Error> {
        if !permit.permits(&self.id) {
            return Err(Error::WrongSource);
        }
        self.consent = Some(permit.consent());
        if self.com.is_some() || !self.live() {
            return Err(Error::TargetLost);
        }
        let mut version = OSVERSIONINFOW {
            dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
            ..Default::default()
        };

        if unsafe { RtlGetVersion(&mut version) }.is_err()
            || !crate::platform::audio::supported_os(version.dwMajorVersion, version.dwBuildNumber)
        {
            return Err(Error::UnsupportedOs);
        }
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .map_err(|_| Error::Activation)?;
        self.com = Some(Com);
        let blob = Arc::new(ActivationBlob::new(self.id.pid));
        let (tx, rx) = mpsc::sync_channel(1);
        let callback: IActivateAudioInterfaceCompletionHandler = Completion {
            tx,
            _blob: blob.clone(),
        }
        .into();
        if !self.live() {
            return Err(Error::TargetLost);
        }
        self.operation = Some(
            unsafe {
                ActivateAudioInterfaceAsync(
                    VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
                    &IAudioClient::IID,
                    Some(&blob.variant),
                    &callback,
                )
            }
            .map_err(|_| Error::Activation)?,
        );
        self.receiver = Some(rx);
        if !self.live() {
            return Err(Error::TargetLost);
        }
        Ok(())
    }
    fn ready(&self) -> bool {
        self.started
    }
    fn poll(&mut self) -> Result<Option<PcmBlock>, Error> {
        if !self.live() {
            return Err(Error::TargetLost);
        }
        if !self.started {
            let receiver = self.receiver.as_ref().ok_or(Error::Stopped)?;
            match receiver.try_recv() {
                Ok(result) => {
                    let c = result?.resolve().map_err(|_| Error::Activation)?;
                    self.receiver = None;
                    self.operation = None;
                    self.finish_activation(c)?;
                }
                Err(mpsc::TryRecvError::Empty) => return Ok(None),
                Err(_) => return Err(Error::Activation),
            }
        }

        let capture = self.capture.as_ref().ok_or(Error::Stopped)?;
        let next = unsafe { capture.GetNextPacketSize() }.map_err(|_| Error::Buffer)?;
        if next == 0 {
            return Ok(None);
        }
        if next > MAX_FRAMES {
            return Err(Error::Buffer);
        }
        let (mut data, mut frames, mut flags, mut position, mut qpc) =
            (std::ptr::null_mut(), 0, 0, 0, 0);
        unsafe {
            capture.GetBuffer(
                &mut data,
                &mut frames,
                &mut flags,
                Some(&mut position),
                Some(&mut qpc),
            )
        }
        .map_err(|_| Error::Buffer)?;
        let result = (|| {
            let length = crate::platform::audio::packet_length(frames, flags)?;

            let data = if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                None
            } else {
                Some(unsafe { std::slice::from_raw_parts(data, length) })
            };
            let bytes = crate::platform::audio::copy_packet(frames, flags, data)?;
            if !self.live() {
                return Err(Error::TargetLost);
            }
            Ok(Some(PcmBlock {
                bytes,
                frames,
                device_position: position,
                qpc_100ns: qpc,
                discontinuity: flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0,
            }))
        })();

        unsafe { capture.ReleaseBuffer(frames) }.map_err(|_| Error::Buffer)?;
        result
    }
    fn stop(&mut self) {
        self.receiver = None;
        self.operation = None;
        if self.started {
            self.started = false;
            if let Some(c) = &self.client {
                unsafe {
                    let _ = c.Stop();
                }
            }
        }
        self.capture = None;
        self.client = None;
        self.event = None;
        self.com = None;
        self.process = None;
        self.consent = None;
    }
}
impl Drop for ProcessAudio {
    fn drop(&mut self) {
        self.stop();
    }
}
