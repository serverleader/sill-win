mod app;
mod files_store;
mod platform;
mod server;
mod server_audio;
mod stream_io;
mod tailscale;
mod tls;

use panespan_core::identity::{b64url, Identity};
use panespan_core::messages::Address;
use panespan_core::origin::Door;
use panespan_core::trust::{ClipboardMode, KeyProtector, Store};
use platform::Platform;
use server::Shared;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

const USAGE: &str = "\
Sill-win: stream selected Windows windows to the stock Sill app

  Sill-win id        [--store DIR]
  Sill-win devices   [--store DIR] list | revoke <fingerprint> | restore <fingerprint>
  Sill-win clipboard [--store DIR] [off | window | session]   show or save the clipboard setting
  Sill-win remote-control [--store DIR] [off | on]            show or save the remote-control setting
  Sill-win windows                          list windows you can stream (Windows)
  Sill-win app       [--store DIR]          open the app: a window and a tray icon (Windows; double-clicking Sill-win.exe does this too)
  Sill-win serve     [--store DIR] [--hwnd NUMBER ... | --title TEXT] [--apps] [--desktop] [door options]
  Sill-win serve     --owned-hwnd 0xHEX [--owned-hwnd 0xHEX ...] [door options]

Choose at least one source option for real capture. Repeat --hwnd with a decimal or 0x-prefixed
handle, use one unique --title, opt into --apps for installed apps, or opt into --desktop to share
your monitors for this Windows host process. --owned-hwnd admits operator-owned windows to a
view-only catalog (repeat, max 16) and cannot be mixed with the other source options.

Door options (nothing is reachable unless you name it):
  --listen IP:PORT   listen on exactly this private or loopback address (repeatable)
  --tailscale        also listen on this PC's Tailscale addresses, port 7455
  --advertise        announce the LAN door over Bonjour as _sill._tcp (needs a LAN --listen)
  --host-name NAME   display name only (1-63 ASCII letters, digits, spaces or hyphens)
  --pair             open a 5-minute pairing window and print its code
  --share-files / --no-share-files   Receive files from paired devices (default on)
  --files-dir PATH   Destination for received files (default Downloads/Sill)
  --lock-on-disconnect   Lock when the last device leaves
  --lock-delay 5|30       Seconds before locking (default 30)
  --lock-away-only        Only lock after an away session
  --privacy-darken        Darken local displays during a session
  --darken-delay 5|30     Seconds before restoring (default 5, dropped connection 30)
  --darken-away-only      Darken only for away sessions
  --allow-remote-desktop  Allow pairing and sharing in an active, unlocked Remote Desktop session
                          (off by default; locked, secure desktop, disconnected and session 0 stay refused)
  --clipboard-images Include PNG/JPEG images with --clipboard session
  --clipboard MODE   off, window or session: opt in to the saved clipboard setting for this run
                     (off by default; MODE must be the saved one; see CLIPBOARD SHARING below)
  --apps             list and launch locally installed Windows apps for this process
  --keyboard         type into the selected window from the paired device (off by default;
                     see KEYBOARD below)
  --remote-control   allow the paired device to move the mouse, click, scroll and type on this PC
                     (off by default; requires `Sill-win remote-control on`; see REMOTE CONTROL)
  --until-stdin-closes   stop, as for Ctrl-C, when standard input closes (how the app runs it)

CLIPBOARD SHARING (off unless the saved setting and this run's --clipboard say the same):
  The device's own Share Clipboard switch says only that it wants to share. This PC's setting,
  saved with `Sill-win clipboard MODE`, picks the path:
    off      the default, and what a missing or damaged setting means: nothing is shared and the
             Windows clipboard is never opened.
    window   the selected window's copies only. Needs a selected-window bridge, which this build
             does not have, so it is refused. It never falls back to the whole clipboard.
    session  the whole Windows clipboard, as stock Sill: SESSION READS OTHER APPS. Text copied in
             any app, passwords included, goes to the paired device while it shares, and the
             device's text replaces the clipboard. Needs `Sill-win clipboard session` once and
             `--clipboard session` on every run; --clipboard alone turns nothing on.
  Owned catalogs and fixtures cannot share. `Sill-win clipboard off` stops a running host at once
  and, like locking this PC, until it is restarted; `devices revoke`, the device's Stop or
  disconnecting drops anything queued.

KEYBOARD (--keyboard, Windows only, off unless you pass it):
  Keys and text from the paired device are posted to the selected window's own message queue,
  never to the desktop or another app: no system-wide input is injected. Only while that window
  is in front and this PC is unlocked. Control and Alt shortcuts, Shift with arrows and dead keys
  are refused rather than typed as something else; some apps ignore posted keys.

REMOTE CONTROL (--remote-control, Windows only, off unless saved on AND passed):
  Lets the paired device move the mouse, click, drag, scroll and type on this PC, in any app,
  for both Whole desktop and a selected window, while connected. Needs `Sill-win remote-control on`
  once and `--remote-control` on every run; --remote-control alone turns nothing on. Never reaches
  the lock screen, UAC or elevated windows. `Sill-win remote-control off` stops input at once.

Test fixture (loopback only, never a real window):
  --synthetic VIDEO.hevc BLANK.hevc CONTROL INPUT_LOG
";

const WINDOW_CLIPBOARD_NOTICE: &str = "\
CLIPBOARD SHARING IS ON for this host process (--clipboard window).
Only text copied inside the selected window is sent, and the device's text goes to the selected
window only: this Windows session's clipboard is never read or replaced, so other apps' copies
stay private. Locking this PC turns sharing off until the host restarts.";
const SESSION_CLIPBOARD_NOTICE: &str = "\
CLIPBOARD SHARING IS ON for this host process (--clipboard session): the WHOLE Windows clipboard.
It reads other apps: text copied in any app, passwords included, goes to the paired device while
it shares, and the device's text replaces this PC's clipboard. `Sill-win clipboard off` or locking
this PC turns sharing off until the host restarts.";
const REMOTE_CONTROL_NOTICE: &str = "\
REMOTE CONTROL IS ON for this host process (--remote-control).
The paired device can move the mouse, click, scroll and type on this PC, in any app, while it is
connected. Locking this PC or `Sill-win remote-control off` stops input at once.";

const NO_CLIPBOARD_BRIDGE: &str = "clipboard window needs a selected-window clipboard bridge, which this build does not have; nothing was shared";

fn fail(message: impl std::fmt::Display) -> ! {
    eprintln!("Sill-win: {message}");
    std::process::exit(1);
}

fn default_store() -> PathBuf {
    #[cfg(windows)]
    if let Some(d) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(d).join("PaneSpan");
    }
    if let Some(d) = std::env::var_os("XDG_STATE_HOME") {
        return PathBuf::from(d).join("panespan");
    }
    match std::env::var_os("HOME") {
        Some(h) => PathBuf::from(h).join(".local/state/panespan"),
        None => fail("no place for the identity: pass --store DIR"),
    }
}

fn protector() -> Box<dyn KeyProtector> {
    #[cfg(windows)]
    {
        Box::new(platform::windows::Dpapi)
    }
    #[cfg(not(windows))]
    {
        Box::new(panespan_core::trust::FileModeOnly)
    }
}

#[derive(Default)]
struct Options {
    store: Option<PathBuf>,
    host_name: Option<String>,
    listen: Vec<SocketAddr>,
    tailscale: bool,
    advertise: bool,
    pair: bool,
    clipboard: ClipboardMode,
    privacy: panespan_core::privacy::PrivacyOptions,
    clipboard_images: bool,
    no_share_files: bool,
    files_dir: Option<PathBuf>,
    keyboard: bool,
    remote_control: bool,
    allow_rdp: bool,
    until_stdin_closes: bool,
    apps: bool,
    desktop: bool,
    hwnds: Vec<isize>,
    owned_hwnds: Vec<usize>,
    title: Option<String>,
    synthetic: Option<[PathBuf; 4]>,
    rest: Vec<String>,
}

fn parse(args: Vec<String>) -> Options {
    let mut o = Options::default();
    let mut it = args.into_iter();
    let value = |it: &mut std::vec::IntoIter<String>, name: &str| {
        it.next()
            .unwrap_or_else(|| fail(format!("{name} needs a value")))
    };
    while let Some(a) = it.next() {
        match a.as_str() {
            "--test-software-live-pid" => {
                fail("live software test mode requires a Windows test-wgc build")
            }
            "--host-name" => {
                o.host_name = Some(
                    validate_host_name(value(&mut it, "--host-name")).unwrap_or_else(|e| fail(e)),
                )
            }
            "--store" => o.store = Some(PathBuf::from(value(&mut it, "--store"))),
            "--listen" => {
                let v = value(&mut it, "--listen");
                o.listen.push(
                    v.parse()
                        .unwrap_or_else(|_| fail(format!("--listen {v}: not IP:PORT"))),
                );
            }
            "--tailscale" => o.tailscale = true,
            "--advertise" => o.advertise = true,
            "--pair" => o.pair = true,
            "--owned-hwnd" => {
                let v = value(&mut it, "--owned-hwnd");
                o.owned_hwnds.push(
                    usize::from_str_radix(v.trim_start_matches("0x"), 16)
                        .unwrap_or_else(|_| fail("owned HWND must be hexadecimal")),
                );
            }
            "--share-files" => o.no_share_files = false,
            "--no-share-files" => o.no_share_files = true,
            "--files-dir" => o.files_dir = Some(value(&mut it, "--files-dir").into()),
            "--lock-on-disconnect" => o.privacy.lock = true,
            "--lock-away-only" => o.privacy.lock_away_only = true,
            "--privacy-darken" => o.privacy.darken = true,
            "--darken-away-only" => o.privacy.darken_away_only = true,
            "--lock-delay" | "--darken-delay" => {
                let delay = match value(&mut it, &a).as_str() {
                    "5" => 5,
                    "30" => 30,
                    _ => fail(format!("{a} accepts 5 or 30 seconds")),
                };
                if a == "--lock-delay" {
                    o.privacy.lock_delay = delay
                } else {
                    o.privacy.darken_delay = delay
                }
            }
            "--clipboard-images" => o.clipboard_images = true,
            "--clipboard" => {
                o.clipboard =
                    clipboard_mode(&value(&mut it, "--clipboard (off, window or session)"))
                        .unwrap_or_else(|e| fail(e))
            }
            "--keyboard" => o.keyboard = true,
            "--remote-control" => o.remote_control = true,
            "--allow-remote-desktop" => o.allow_rdp = true,
            "--until-stdin-closes" => o.until_stdin_closes = true,
            "--apps" => o.apps = true,
            "--desktop" => o.desktop = true,
            "--hwnd" => {
                let v = value(&mut it, "--hwnd");
                let (digits, radix) = v
                    .strip_prefix("0x")
                    .or_else(|| v.strip_prefix("0X"))
                    .map_or((v.as_str(), 10), |hex| (hex, 16));
                let hwnd = usize::from_str_radix(digits, radix)
                    .ok()
                    .filter(|&h| h != 0 && !digits.starts_with('+'))
                    .unwrap_or_else(|| {
                        fail(format!(
                            "--hwnd {v}: expected a nonzero decimal or 0x-prefixed handle"
                        ))
                    }) as isize;
                if o.hwnds.contains(&hwnd) {
                    fail(format!("duplicate --hwnd {v}"));
                }
                o.hwnds.push(hwnd);
            }
            "--title" => {
                let title = value(&mut it, "--title");
                if title.trim().is_empty() || o.title.replace(title).is_some() {
                    fail("--title requires one nonempty window title");
                }
            }
            "--synthetic" => {
                let mut p = || PathBuf::from(value(&mut it, "--synthetic"));
                o.synthetic = Some([p(), p(), p(), p()]);
            }
            _ => o.rest.push(a),
        }
    }
    if o.title.is_some() && !o.hwnds.is_empty() {
        fail("choose --title or explicit --hwnd values");
    }
    o
}

fn open_store(o: &Options) -> Store {
    let dir = o.store.clone().unwrap_or_else(default_store);
    Store::open(dir, protector()).unwrap_or_else(|e| fail(e))
}

fn devices(o: &Options) {
    let store = open_store(o);
    match o
        .rest
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        [] | ["list"] => {
            let t = store.load_trust().unwrap_or_else(|e| fail(e));
            for d in &t.paired {
                println!("paired   {}  {} ({})", d.fingerprint, d.name, d.method);
            }
            for r in &t.revoked {
                println!("revoked  {r}");
            }
            if t.paired.is_empty() && t.revoked.is_empty() {
                println!("No devices.");
            }
        }
        ["revoke", who] => match store.revoke(who).unwrap_or_else(|e| fail(e)) {
            Some(fp) => {
                println!("Revoked {fp}. A running host closes its session within a second.")
            }
            None => fail("no single paired device matches that"),
        },
        ["restore", fp] => {
            if store.unrevoke(fp).unwrap_or_else(|e| fail(e)) {
                println!("{fp} may pair again. It is not trusted until it does.");
            } else {
                fail("that key is not revoked");
            }
        }
        _ => fail(USAGE),
    }
}

fn clipboard_mode_eligible(owned: bool, fixture: bool) -> bool {
    !owned && !fixture
}

fn clipboard_mode(name: &str) -> Result<ClipboardMode, String> {
    ClipboardMode::parse(name)
        .ok_or_else(|| format!("clipboard {name:?}: expected off, window or session"))
}

fn saved_clipboard(o: &Options) -> Result<ClipboardMode, String> {
    let dir = o.store.clone().unwrap_or_else(default_store);
    if !dir.exists() {
        return Ok(ClipboardMode::Off);
    }
    open_store(o).load_clipboard().map_err(|e| e.to_string())
}

fn saved_remote_control(o: &Options) -> Result<bool, String> {
    let dir = o.store.clone().unwrap_or_else(default_store);
    if !dir.exists() {
        return Ok(false);
    }
    open_store(o)
        .load_remote_control()
        .map_err(|e| e.to_string())
}

fn check_remote_control(
    flag: bool,
    eligible: bool,
    saved: impl FnOnce() -> Result<bool, String>,
) -> Result<(), String> {
    if !flag {
        return Ok(());
    }
    if !eligible {
        return Err("remote control is unavailable for owned catalogs and fixtures".into());
    }
    match saved() {
        Ok(true) => Ok(()),
        Ok(false) => Err(
            "--remote-control: the saved remote-control setting is off; save it first with `Sill-win remote-control on`; remote control stays off"
                .into(),
        ),
        Err(e) => Err(format!(
            "--remote-control: the remote-control setting cannot be read, so it is off ({e}); remote control stays off"
        )),
    }
}

fn remote_control_setting(store: &Store, rest: &[String]) -> Result<String, String> {
    match rest {
        [] => match store.load_remote_control() {
            Ok(true) => Ok("on".into()),
            Ok(false) => Ok("off".into()),
            Err(e) => Ok(format!("off (the saved setting cannot be read: {e})")),
        },
        [name] => {
            let enabled = match name.as_str() {
                "off" => false,
                "on" => true,
                _ => return Err(format!("remote-control {name:?}: expected off or on")),
            };
            store
                .save_remote_control(enabled)
                .map_err(|e| e.to_string())?;
            Ok(if enabled {
                "on: the paired device can move the mouse, click and type on this PC, in any app, when started with `serve --remote-control`; a run without it stays off.".into()
            } else {
                "off. A running host stops remote control now.".into()
            })
        }
        _ => Err("remote-control takes one of off or on".into()),
    }
}

fn check_clipboard(
    mode: ClipboardMode,
    eligible: bool,
    bridge: bool,
    saved: impl FnOnce() -> Result<ClipboardMode, String>,
) -> Result<(), String> {
    if mode == ClipboardMode::Off {
        return Ok(());
    }
    if !eligible {
        return Err("clipboard sharing is unavailable for owned catalogs and fixtures".into());
    }
    if mode == ClipboardMode::Window && !bridge {
        return Err(NO_CLIPBOARD_BRIDGE.into());
    }
    let name = mode.name();
    match saved() {
        Ok(saved) if saved == mode => Ok(()),
        Ok(saved) => Err(format!(
            "--clipboard {name}: the saved clipboard setting is {}; save it first with `Sill-win clipboard {name}`; nothing was shared",
            saved.name()
        )),
        Err(e) => Err(format!(
            "--clipboard {name}: the clipboard setting cannot be read, so it is off ({e}); nothing was shared"
        )),
    }
}

fn clipboard_setting(store: &Store, rest: &[String], bridge: bool) -> Result<String, String> {
    match rest {
        [] => match store.load_clipboard() {
            Ok(mode) => Ok(mode.name().into()),
            Err(e) => Ok(format!("off (the saved setting cannot be read: {e})")),
        },
        [name] => {
            let mode = clipboard_mode(name)?;
            if mode == ClipboardMode::Window && !bridge {
                return Err(format!(
                    "{NO_CLIPBOARD_BRIDGE}; the saved setting is unchanged"
                ));
            }
            store.save_clipboard(mode).map_err(|e| e.to_string())?;
            Ok(match mode {
                ClipboardMode::Off => "off. A running host stops sharing now.".into(),
                ClipboardMode::Window => "window. Share with `serve --clipboard window`.".into(),
                ClipboardMode::Session => "session: reads other apps' copied text and lets the device replace the Windows clipboard. Share with `serve --clipboard session`; a run without it shares nothing.".into(),
            })
        }
        _ => Err("clipboard takes one of off, window or session".into()),
    }
}

fn make_platform(o: &Options) -> Arc<dyn Platform> {
    let fixture = o.synthetic.is_some();

    if o.clipboard_images && o.clipboard != ClipboardMode::Session {
        fail("--clipboard-images requires --clipboard session")
    }
    check_clipboard(
        o.clipboard,
        clipboard_mode_eligible(!o.owned_hwnds.is_empty(), fixture),
        platform::WINDOW_CLIPBOARD_BRIDGE,
        || saved_clipboard(o),
    )
    .unwrap_or_else(|e| fail(e));
    check_remote_control(
        o.remote_control,
        clipboard_mode_eligible(!o.owned_hwnds.is_empty(), fixture),
        || saved_remote_control(o),
    )
    .unwrap_or_else(|e| fail(e));

    if o.synthetic.is_none() {
        input_log(o);
    }
    if !o.owned_hwnds.is_empty() {
        if !o.hwnds.is_empty()
            || o.title.is_some()
            || o.synthetic.is_some()
            || o.apps
            || o.desktop
            || o.clipboard != ClipboardMode::Off
            || o.keyboard
            || o.remote_control
            || o.allow_rdp
        {
            fail("owned catalog cannot mix with other target selectors or opt-ins");
        }

        if o.owned_hwnds.len() > 16
            || o.owned_hwnds
                .iter()
                .enumerate()
                .any(|(i, h)| *h == 0 || o.owned_hwnds[..i].contains(h))
        {
            fail("admit 1 to 16 distinct nonzero owned HWNDs");
        }
        #[cfg(windows)]
        {
            let windows = o
                .owned_hwnds
                .iter()
                .map(|h| platform::windows::owned::admit(*h))
                .collect::<Result<Vec<_>, _>>()
                .unwrap_or_else(|e| fail(e));
            return Arc::new(
                platform::owned_catalog::OwnedCatalog::new(windows).unwrap_or_else(|e| fail(e)),
            );
        }
        #[cfg(not(windows))]
        fail("owned catalog requires Windows");
    }

    if let Some([video, blank, control, log]) = &o.synthetic {
        if o.tailscale || o.advertise || o.listen.iter().any(|a| !a.ip().is_loopback()) {
            fail("the test fixture runs on loopback only");
        }
        println!("TEST FIXTURE: replaying a recording. No real window is captured or controlled.");
        let fixture = platform::synthetic::Synthetic::new(
            video.clone(),
            blank.clone(),
            control.clone(),
            log.clone(),
        )
        .allowing_rdp(o.allow_rdp);
        let fixture = fixture.still_after(still_after(o));
        return Arc::new(fixture.printing_input(input_log(o)));
    }
    #[cfg(windows)]
    {
        use platform::windows::WindowsPlatform;
        let platform = match o.title.as_deref() {
            Some(title) => WindowsPlatform::from_title_with_features(
                title,
                o.host_name.as_deref(),
                o.clipboard == ClipboardMode::Session,
                o.apps,
                o.desktop,
                o.allow_rdp,
            ),
            None => WindowsPlatform::new_with_features(
                &o.hwnds,
                o.host_name.as_deref(),
                o.clipboard == ClipboardMode::Session,
                o.apps,
                o.desktop,
                o.allow_rdp,
            ),
        }
        .unwrap_or_else(|e| fail(e));
        let platform = {
            let mut platform = platform;
            platform.clipboard_images = o.clipboard_images;
            if o.keyboard {
                platform.enable_keyboard();
            }
            if o.remote_control {
                platform.enable_remote_control();
            }
            platform
        };

        Arc::new(platform)
    }
    #[cfg(not(windows))]
    {
        fail("capturing a window needs Windows; on this system only --synthetic runs")
    }
}

fn host_shared(
    o: &Options,
    identity: Identity,
    store: Store,
    platform: Arc<dyn Platform>,
    addresses: Vec<Address>,
    remote_port: u16,
    test_origin: server::TestOrigin,
    require_pairing: server::RequirePairing,
) -> Result<Shared, String> {
    Shared::new_with_apps(
        identity,
        store,
        platform,
        addresses,
        remote_port,
        o.host_name.clone(),
        o.clipboard,
        o.apps,
        o.advertise,
        test_origin,
        require_pairing,
    )
    .map(|mut shared| {
        shared.privacy.get_mut().unwrap().options = o.privacy;
        shared.share_files = !o.no_share_files;
        if let Some(dir) = &o.files_dir {
            shared.files_dir = Some(dir.clone())
        }
        shared.with_remote_control(o.remote_control)
    })
}

fn open_doors(o: &Options, binds: &[SocketAddr]) -> Result<Vec<server::Listening>, String> {
    server::listen(o.advertise, binds)
}

type OpenHost = (
    server::TestOrigin,
    server::RequirePairing,
    Vec<server::Listening>,
);

fn open_host(o: &Options, binds: &[SocketAddr]) -> Result<OpenHost, String> {
    let test_origin = server::TestOrigin::at_start(o.advertise);
    let require_pairing = server::RequirePairing::at_start(o.advertise);
    Ok((test_origin, require_pairing, open_doors(o, binds)?))
}

fn still_after(o: &Options) -> Option<f64> {
    o.synthetic.as_ref()?;
    let raw = std::env::var_os("SILL_TEST_STILL_AFTER")?;
    platform::synthetic::still_after(Some(&raw.to_string_lossy()))
}

fn input_log(o: &Options) -> bool {
    server::input_log_at_start(o.synthetic.is_some())
}

fn keyframe_ignore(o: &Options) -> server::KeyframeIgnore {
    server::KeyframeIgnore::at_start(o.synthetic.is_some())
}

fn serve(o: Options) {
    if o.listen.is_empty() && !o.tailscale {
        fail("nothing to listen on: name a --listen address or --tailscale");
    }

    if !o.rest.is_empty() {
        fail("unexpected serve argument; use --help for supported options");
    }
    let platform = make_platform(&o);

    match o.clipboard {
        ClipboardMode::Off => {}
        ClipboardMode::Window => {
            if !platform.window_clipboard_available() {
                fail(NO_CLIPBOARD_BRIDGE);
            }
            println!("{WINDOW_CLIPBOARD_NOTICE}");
        }
        ClipboardMode::Session => {
            if !platform.clipboard_available() {
                fail("--clipboard session requires the real Windows clipboard backend");
            }
            println!("{SESSION_CLIPBOARD_NOTICE}");
        }
    }
    if o.keyboard && !platform.keyboard_available() {
        fail("--keyboard requires the real Windows window backend");
    }
    if o.remote_control {
        if !platform.remote_control_available() {
            fail("--remote-control requires the real Windows backend");
        }
        println!("{REMOTE_CONTROL_NOTICE}");
    }
    if o.apps && !platform.apps_available() {
        fail("--apps requires the real Windows AppsFolder backend");
    }
    if o.desktop && !platform.desktop_available() {
        fail("--desktop requires the real Windows capture backend");
    }
    let store = open_store(&o);
    let _host_lock = store.lock_host().unwrap_or_else(|e| fail(e));
    let identity = store.load_or_create_identity().unwrap_or_else(|e| fail(e));
    store.load_trust().unwrap_or_else(|e| fail(e));

    let mut binds: Vec<SocketAddr> = o.listen.clone();
    let mut addresses = Vec::new();
    if o.tailscale {
        let ips: Vec<IpAddr> = tailscale::addresses().unwrap_or_else(|e| fail(e));
        for ip in ips {
            binds.push(SocketAddr::new(ip, tailscale::PORT));
            addresses.push(Address {
                host: ip.to_string(),
                kind: "vpn".into(),
                via: "Tailscale".into(),
            });
        }
    }
    let keyframe_ignore = keyframe_ignore(&o);
    let (test_origin, require_pairing, listeners) =
        open_host(&o, &binds).unwrap_or_else(|e| fail(e));
    let lan = listeners
        .iter()
        .find(|(_, d, _)| *d == Door::Lan)
        .map(|(_, _, a)| *a);
    if o.advertise && !matches!(lan, Some(SocketAddr::V4(_))) {
        fail("--advertise needs an IPv4 LAN --listen address");
    }
    let remote_port = if o.tailscale {
        tailscale::PORT
    } else {
        listeners[0].2.port()
    };
    let recognition = identity.recognition_key;
    let host_fp = identity.fingerprint;
    println!(
        "Host ID {} ({}).",
        identity.mac_id(),
        &b64url(&host_fp)[..10]
    );

    let shared = Arc::new(
        host_shared(
            &o,
            identity,
            store,
            platform.clone(),
            addresses,
            remote_port,
            test_origin,
            require_pairing,
        )
        .unwrap_or_else(|e| fail(e))
        .ignoring(keyframe_ignore),
    );
    let configs = Arc::new(tls::configs(&shared.identity, &shared).unwrap_or_else(|e| fail(e)));

    let mut pairing_addrs: Vec<SocketAddr> = listeners
        .iter()
        .filter(|(_, d, _)| *d == Door::Lan)
        .map(|(_, _, a)| *a)
        .collect();
    pairing_addrs.extend(
        listeners
            .iter()
            .filter(|(_, d, _)| *d == Door::Loopback)
            .map(|(_, _, a)| *a),
    );
    if o.pair {
        let (sentence, link) = shared
            .open_pairing_offer(server::now(), &pairing_addrs)
            .unwrap_or_else(|| fail("the pairing window could not open"));
        println!("{sentence}");
        if o.until_stdin_closes {
            println!("Pairing link: {}", link.to_url());
        }
    }

    #[cfg(windows)]
    let _advertisement = lan.filter(|_| o.advertise).and_then(|a| match a {
        SocketAddr::V4(v4) => Some(
            platform::windows::Advertisement::start(
                &shared.host_name,
                *v4.ip(),
                v4.port(),
                &recognition,
            )
            .unwrap_or_else(|e| fail(e)),
        ),
        SocketAddr::V6(_) => None,
    });
    #[cfg(not(windows))]
    let _ = (recognition, lan);

    if o.until_stdin_closes {
        std::thread::spawn(|| {
            let mut sink = [0u8; 256];
            let mut input = std::io::stdin();
            while matches!(std::io::Read::read(&mut input, &mut sink), Ok(n) if n > 0) {}
            exit_signal::request_stop();
        });
    }

    let doors = listeners.into_iter().map(|(l, d, _)| (l, d)).collect();
    server::run(shared, configs, doors);
}

#[derive(Debug, PartialEq, Eq)]
enum Launch {
    Help,
    App,
    Command(String, Vec<String>),
}

fn classify_launch(mut args: Vec<String>, own_console: bool) -> Launch {
    if args.is_empty() {
        return if own_console {
            Launch::App
        } else {
            Launch::Help
        };
    }
    if matches!(args[0].as_str(), "-h" | "--help" | "help") {
        return Launch::Help;
    }
    let command = args.remove(0);
    Launch::Command(command, args)
}

fn launched_on_own_console() -> bool {
    #[cfg(windows)]
    {
        platform::windows::app_window::launched_on_own_console()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn run_app(options: Options) {
    if !options.rest.is_empty() {
        fail("app takes only --store DIR");
    }
    #[cfg(windows)]
    platform::windows::app_window::run(options.store.clone().unwrap_or_else(default_store))
        .unwrap_or_else(|e| fail(e));
    #[cfg(not(windows))]
    {
        let _ = options;
        fail("the app window needs Windows; use `serve` here");
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let own_console = args.is_empty() && launched_on_own_console();
    let (command, rest) = match classify_launch(args, own_console) {
        Launch::Help => {
            print!("{USAGE}");
            return;
        }
        Launch::App => {
            run_app(Options::default());
            return;
        }
        Launch::Command(command, rest) => (command, rest),
    };
    let options = parse(rest);
    match command.as_str() {
        "id" => {
            let store = open_store(&options);
            let id = store.load_or_create_identity().unwrap_or_else(|e| fail(e));
            println!("{}  {}", id.mac_id(), b64url(&id.fingerprint));
        }
        "devices" => devices(&options),
        "serve" => serve(options),
        "clipboard" => {
            let bridge = platform::WINDOW_CLIPBOARD_BRIDGE;
            let store = open_store(&options);
            let said = clipboard_setting(&store, &options.rest, bridge);
            println!("Clipboard: {}", said.unwrap_or_else(|e| fail(e)));
        }
        "remote-control" => {
            let store = open_store(&options);
            let said = remote_control_setting(&store, &options.rest);
            println!("Remote control: {}", said.unwrap_or_else(|e| fail(e)));
        }

        #[cfg(windows)]
        "windows" => platform::windows::print_windows(),
        "app" => run_app(options),
        _ => fail(USAGE),
    }
}

fn validate_host_name(name: String) -> Result<String, &'static str> {
    if name.is_empty()
        || name.len() > 63
        || name.trim() != name
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b' ' || b == b'-')
        || !name.bytes().any(|b| b.is_ascii_alphanumeric())
    {
        return Err("--host-name requires 1-63 ASCII letters, digits, spaces or hyphens, no edge spaces, and at least one letter or digit");
    }
    Ok(name)
}

mod exit_signal {
    use std::sync::atomic::{AtomicI32, Ordering};

    const SIGHUP: i32 = 1;
    const SIGINT: i32 = 2;
    const SIGTERM: i32 = 15;

    static CAUGHT: AtomicI32 = AtomicI32::new(0);

    pub fn caught() -> Option<i32> {
        Some(CAUGHT.load(Ordering::SeqCst)).filter(|sig| *sig != 0)
    }

    pub fn request_stop() {
        catch(SIGTERM);
    }

    fn catch(sig: i32) {
        let first = CAUGHT.compare_exchange(0, sig, Ordering::SeqCst, Ordering::SeqCst);
        if first.is_err() {
            die(sig);
        }
    }

    #[cfg(unix)]
    mod native {
        use super::{SIGHUP, SIGINT, SIGTERM};

        const SIG_DFL: usize = 0;
        const SIG_IGN: usize = 1;

        extern "C" {
            fn signal(sig: i32, handler: usize) -> usize;
            fn kill(pid: i32, sig: i32) -> i32;
            fn getpid() -> i32;
            fn usleep(microseconds: u32) -> i32;
            fn _exit(status: i32) -> !;
        }

        extern "C" fn handler(sig: i32) {
            super::catch(sig);
        }

        pub fn install() {
            for sig in [SIGINT, SIGTERM, SIGHUP] {
                unsafe {
                    if signal(sig, SIG_IGN) != SIG_IGN {
                        signal(sig, handler as extern "C" fn(i32) as usize);
                    }
                }
            }
        }

        pub fn die(sig: i32) -> ! {
            unsafe {
                signal(sig, SIG_DFL);
                kill(getpid(), sig);
                usleep(500_000);
                _exit(128 + sig)
            }
        }
    }

    #[cfg(windows)]
    mod native {
        use super::{SIGHUP, SIGINT, SIGTERM};

        #[link(name = "kernel32")]
        extern "system" {
            fn SetConsoleCtrlHandler(
                handler: Option<unsafe extern "system" fn(u32) -> i32>,
                add: i32,
            ) -> i32;
            fn GetCurrentProcess() -> *mut core::ffi::c_void;
            fn TerminateProcess(process: *mut core::ffi::c_void, status: u32) -> i32;
        }

        unsafe extern "system" fn handler(event: u32) -> i32 {
            let sig = match event {
                0 | 1 => SIGINT,
                2 => SIGHUP,
                5 | 6 => SIGTERM,
                _ => return 0,
            };
            super::catch(sig);
            while sig != SIGINT {
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
            1
        }

        pub fn install() {
            unsafe { SetConsoleCtrlHandler(Some(handler), 1) };
        }

        pub fn die(sig: i32) -> ! {
            unsafe { TerminateProcess(GetCurrentProcess(), 128 + sig as u32) };
            loop {
                std::thread::park();
            }
        }
    }

    pub use native::{die, install};
}

#[cfg(windows)]
mod window_admission {
    use std::sync::atomic::{AtomicBool, Ordering};

    pub struct Binding {
        pub id: u32,
        pub hwnd: isize,
        pub owner: (u32, u32),
        retired: AtomicBool,
    }

    impl Binding {
        pub fn new(index: usize, hwnd: isize, owner: (u32, u32)) -> Result<Self, String> {
            let id = u32::try_from(index)
                .ok()
                .and_then(|n| n.checked_add(1))
                .ok_or("too many windows")?;
            Self::with_id(id, hwnd, owner)
        }

        pub fn with_id(id: u32, hwnd: isize, owner: (u32, u32)) -> Result<Self, String> {
            if id == 0 {
                return Err("source ID zero is reserved".into());
            }
            Ok(Self {
                id,
                hwnd,
                owner,
                retired: AtomicBool::new(false),
            })
        }

        pub fn matches(&self, owner: Option<(u32, u32)>) -> bool {
            if owner != Some(self.owner) {
                self.retired.store(true, Ordering::SeqCst);
                return false;
            }
            !self.retired.load(Ordering::SeqCst)
        }

        pub fn available(&self, owner: Option<(u32, u32)>, shown: bool, unlocked: bool) -> bool {
            self.matches(owner) && shown && unlocked
        }
    }

    pub fn logical_points(pixels: i32, dpi: u32) -> Option<i32> {
        if dpi == 0 || pixels <= 0 {
            return None;
        }
        let dpi = i64::from(dpi);
        i32::try_from(((i64::from(pixels) * 96 + dpi / 2) / dpi).max(1)).ok()
    }
}
