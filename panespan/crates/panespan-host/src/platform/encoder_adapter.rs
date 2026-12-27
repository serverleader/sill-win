#![cfg_attr(not(windows), allow(dead_code))]

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub luid: u64,

    pub software: bool,

    pub has_hevc_encoder: bool,
}

pub fn pick(candidates: &[Candidate]) -> Option<usize> {
    candidates
        .iter()
        .position(|c| !c.software && c.has_hevc_encoder)
}

pub fn step_message(step: &str, detail: &str) -> String {
    format!("{step}: {detail}")
}
