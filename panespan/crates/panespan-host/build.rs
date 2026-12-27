use std::env;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

const SURFACE: [u8; 3] = [0x16, 0x1B, 0x22];
const TEXT: [u8; 3] = [0xE8, 0xED, 0xF2];
const ACCENT: [u8; 3] = [0x3D, 0xDC, 0x97];
const ICON_SIZES: [u32; 4] = [16, 32, 48, 256];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../panespan-core/src/messages.rs");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));

    let messages_path = manifest_dir.join("../panespan-core/src/messages.rs");
    let messages_src = fs::read_to_string(&messages_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", messages_path.display()));
    let (version_str, version_parts) = extract_host_version(&messages_src);

    let ico_bytes = build_ico(&ICON_SIZES);
    fs::write(out_dir.join("Sill-win.ico"), ico_bytes).expect("failed to write Sill-win.ico");

    for bin_name in ["Sill-win", "panespan"] {
        let rc_name = format!("{bin_name}.rc");
        let res_name = format!("{bin_name}.res");
        let rc_text = render_rc(bin_name, &version_str, version_parts);
        fs::write(out_dir.join(&rc_name), rc_text)
            .unwrap_or_else(|e| panic!("failed to write {rc_name}: {e}"));
        compile_rc(&out_dir, &rc_name, &res_name);
        let res_path = out_dir.join(&res_name);
        println!("cargo:rustc-link-arg-bin={bin_name}={}", res_path.display());
    }
}

fn extract_host_version(source: &str) -> (String, [u16; 4]) {
    let needle = "\"hostVersion\":";
    let mut found: Option<String> = None;
    let mut rest = source;
    while let Some(idx) = rest.find(needle) {
        let after = rest[idx + needle.len()..].trim_start();
        let after_quote = after
            .strip_prefix('"')
            .expect("hostVersion value must be a JSON string");
        let end = after_quote
            .find('"')
            .expect("unterminated hostVersion string");
        let value = after_quote[..end].to_string();
        match &found {
            None => found = Some(value),
            Some(prev) if prev == &value => {}
            Some(prev) => {
                panic!("conflicting hostVersion values in messages.rs: {prev:?} vs {value:?}")
            }
        }
        rest = &after_quote[end + 1..];
    }
    let version = found.expect("no hostVersion found in panespan-core/src/messages.rs");
    let parts: Vec<u16> = version
        .split('.')
        .map(|part| {
            assert!(
                !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()),
                "invalid hostVersion component {part:?} in {version:?}"
            );
            part.parse::<u16>()
                .unwrap_or_else(|e| panic!("hostVersion component {part:?} out of u16 range: {e}"))
        })
        .collect();
    assert_eq!(
        parts.len(),
        3,
        "expected MAJOR.MINOR.PATCH hostVersion, got {version:?}"
    );
    (version, [parts[0], parts[1], parts[2], 0])
}

fn sdf_round_rect(px: f64, py: f64, x: f64, y: f64, w: f64, h: f64, r: f64) -> f64 {
    let cx = x + w * 0.5;
    let cy = y + h * 0.5;
    let qx = (px - cx).abs() - (w * 0.5 - r);
    let qy = (py - cy).abs() - (h * 0.5 - r);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

fn sample_icon(px: f64, py: f64) -> [u8; 4] {
    if sdf_round_rect(px, py, 0.0, 0.0, 256.0, 256.0, 56.0) > 0.0 {
        return [0, 0, 0, 0];
    }
    let mut color = SURFACE;

    if sdf_round_rect(px, py, 44.0, 56.0, 132.0, 108.0, 24.0).abs() <= 6.0 {
        color = TEXT;
    }

    if sdf_round_rect(px, py, 44.0, 176.0, 132.0, 12.0, 6.0) <= 0.0 {
        color = TEXT;
    }

    if sdf_round_rect(px, py, 116.0, 92.0, 108.0, 132.0, 30.0) <= 0.0 {
        color = SURFACE;
    }

    if sdf_round_rect(px, py, 128.0, 104.0, 84.0, 108.0, 18.0) <= 0.0 {
        color = ACCENT;
    }
    [color[0], color[1], color[2], 255]
}

fn render_ico_dib(size: u32) -> Vec<u8> {
    const SUB: u32 = 4;
    let samples = (SUB * SUB) as u32;
    let scale = 256.0 / (size as f64);
    let mask_stride = (size.div_ceil(32) * 4) as usize;
    let pixel_bytes = (size * size * 4) as usize;
    let mask_bytes = (size as usize) * mask_stride;

    let mut out = Vec::with_capacity(40 + pixel_bytes + mask_bytes);

    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(size as i32).to_le_bytes());
    out.extend_from_slice(&((size * 2) as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&((pixel_bytes + mask_bytes) as u32).to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());

    let mut and_mask = vec![0u8; mask_bytes];

    for row in 0..size {
        let iy = size - 1 - row;
        for ix in 0..size {
            let (mut r_sum, mut g_sum, mut b_sum, mut a_sum) = (0u32, 0u32, 0u32, 0u32);
            for sy in 0..SUB {
                let py = (iy as f64 + (sy as f64 + 0.5) / SUB as f64) * scale;
                for sx in 0..SUB {
                    let px = (ix as f64 + (sx as f64 + 0.5) / SUB as f64) * scale;
                    let [r, g, b, a] = sample_icon(px, py);
                    if a > 0 {
                        r_sum += r as u32;
                        g_sum += g as u32;
                        b_sum += b as u32;
                        a_sum += 1;
                    }
                }
            }
            let (r, g, b, a) = if a_sum == 0 {
                (0u8, 0u8, 0u8, 0u8)
            } else {
                let r = ((r_sum + a_sum / 2) / a_sum) as u8;
                let g = ((g_sum + a_sum / 2) / a_sum) as u8;
                let b = ((b_sum + a_sum / 2) / a_sum) as u8;
                let a = ((a_sum * 255 + samples / 2) / samples) as u8;
                (r, g, b, a)
            };
            out.extend_from_slice(&[b, g, r, a]);
            if a == 0 {
                let byte_idx = (row as usize) * mask_stride + (ix as usize) / 8;
                and_mask[byte_idx] |= 0x80u8 >> (ix % 8);
            }
        }
    }
    out.extend_from_slice(&and_mask);
    out
}

fn build_ico(sizes: &[u32]) -> Vec<u8> {
    let images: Vec<(u32, Vec<u8>)> = sizes.iter().map(|&s| (s, render_ico_dib(s))).collect();
    let mut ico = Vec::new();

    ico.extend_from_slice(&0u16.to_le_bytes());
    ico.extend_from_slice(&1u16.to_le_bytes());
    ico.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut offset = 6u32 + (images.len() as u32) * 16u32;
    for (size, data) in &images {
        let dim = if *size >= 256 { 0u8 } else { *size as u8 };
        ico.push(dim);
        ico.push(dim);
        ico.push(0);
        ico.push(0);
        ico.extend_from_slice(&1u16.to_le_bytes());
        ico.extend_from_slice(&32u16.to_le_bytes());
        ico.extend_from_slice(&(data.len() as u32).to_le_bytes());
        ico.extend_from_slice(&offset.to_le_bytes());
        offset += data.len() as u32;
    }
    for (_, data) in &images {
        ico.extend_from_slice(data);
    }
    ico
}

fn render_rc(bin_name: &str, version_str: &str, parts: [u16; 4]) -> String {
    let [maj, min, pat, bld] = parts;
    format!(
        r#"1 ICON "Sill-win.ico"

1 VERSIONINFO
FILEVERSION {maj},{min},{pat},{bld}
PRODUCTVERSION {maj},{min},{pat},{bld}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "Comments", "Unofficial independent Windows host for the Sill iPhone and iPad app"
      VALUE "CompanyName", "Sill-win contributors"
      VALUE "FileDescription", "Sill-win"
      VALUE "FileVersion", "{version_str}"
      VALUE "InternalName", "{bin_name}"
      VALUE "LegalCopyright", "Apache-2.0 (see LICENSE and NOTICE)"
      VALUE "OriginalFilename", "{bin_name}.exe"
      VALUE "ProductName", "Sill-win"
      VALUE "ProductVersion", "{version_str}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0409, 1200
  END
END
"#
    )
}

fn compile_rc(out_dir: &Path, rc_name: &str, res_name: &str) {
    let candidates: &[&str] = if cfg!(windows) {
        &["win-zigrc", "rc.exe"]
    } else {
        &["win-zigrc"]
    };
    for tool in candidates {
        let status = Command::new(tool)
            .current_dir(out_dir)
            .args(["/c", "65001", "/fo", res_name, "--", rc_name])
            .status();
        match status {
            Ok(s) if s.success() => return,
            Ok(s) => panic!("{tool} failed compiling {rc_name} with status {s}"),
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => panic!("failed to launch {tool}: {e}"),
        }
    }
    panic!(
        "no Windows resource compiler found (tried {candidates:?}); build via panespan/scripts/cross-windows.sh or with rc.exe on PATH"
    );
}
