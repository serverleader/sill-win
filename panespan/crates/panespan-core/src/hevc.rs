pub const NAL_VPS: u8 = 32;
pub const NAL_SPS: u8 = 33;
pub const NAL_PPS: u8 = 34;
pub const NAL_AUD: u8 = 35;

pub fn nal_type(nal: &[u8]) -> Option<u8> {
    nal.first().map(|b| (b >> 1) & 0x3F)
}

pub fn split_annex_b(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(starts.len());
    for (n, &s) in starts.iter().enumerate() {
        let mut end = starts.get(n + 1).map_or(data.len(), |next| next - 3);
        while end > s && data[end - 1] == 0 {
            end -= 1;
        }
        if end > s {
            out.push(&data[s..end]);
        }
    }
    out
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccessUnit {
    pub parameter_sets: Option<Vec<Vec<u8>>>,

    pub payload: Vec<u8>,
    pub is_keyframe: bool,
}

pub fn convert(annex_b: &[u8]) -> AccessUnit {
    let (mut vps, mut sps, mut pps) = (None, None, None);
    let mut unit = AccessUnit::default();
    for nal in split_annex_b(annex_b) {
        match nal_type(nal) {
            Some(NAL_VPS) => vps = Some(nal.to_vec()),
            Some(NAL_SPS) => sps = Some(nal.to_vec()),
            Some(NAL_PPS) => pps = Some(nal.to_vec()),
            Some(NAL_AUD) | None => {}
            Some(t) => {
                unit.is_keyframe |= (16..=23).contains(&t);
                unit.payload
                    .extend_from_slice(&(nal.len() as u32).to_be_bytes());
                unit.payload.extend_from_slice(nal);
            }
        }
    }
    if let (Some(v), Some(s), Some(p)) = (vps, sps, pps) {
        unit.parameter_sets = Some(vec![v, s, p]);
    }
    unit
}

pub fn encode_parameter_sets(sets: &[Vec<u8>]) -> Option<Vec<u8>> {
    let mut d = vec![4u8, u8::try_from(sets.len()).ok()?];
    for s in sets {
        d.extend_from_slice(&u16::try_from(s.len()).ok()?.to_be_bytes());
        d.extend_from_slice(s);
    }
    Some(d)
}
