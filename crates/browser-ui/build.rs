/// Exact subset of GStreamer 1.0 plugins requested by `servo 0.9` (`gstreamer_plugins.rs`)
/// on Windows so `GStreamerBackend::init_with_plugins` loads in ~50ms instead of scanning
/// 230+ unused system plugins.
#[cfg(windows)]
const SERVO_WINDOWS_GST_PLUGINS: &[&str] = &[
    "gstcoreelements.dll",
    "gstnice.dll",
    "gstapp.dll",
    "gstaudioconvert.dll",
    "gstaudioresample.dll",
    "gstgio.dll",
    "gstogg.dll",
    "gstopengl.dll",
    "gstopus.dll",
    "gstplayback.dll",
    "gsttheora.dll",
    "gsttypefindfunctions.dll",
    "gstvideoconvertscale.dll",
    "gstvolume.dll",
    "gstvorbis.dll",
    "gstaudiofx.dll",
    "gstaudioparsers.dll",
    "gstautodetect.dll",
    "gstdeinterlace.dll",
    "gstid3demux.dll",
    "gstinterleave.dll",
    "gstisomp4.dll",
    "gstmatroska.dll",
    "gstrtp.dll",
    "gstrtpmanager.dll",
    "gstvideofilter.dll",
    "gstvpx.dll",
    "gstwavparse.dll",
    "gstaudiobuffersplit.dll",
    "gstdtls.dll",
    "gstid3tag.dll",
    "gstproxy.dll",
    "gstvideoparsersbad.dll",
    "gstwebrtc.dll",
    "gstlibav.dll",
    "gstwasapi.dll",
];

#[cfg(windows)]
fn stage_gstreamer_plugins() {
    use std::path::PathBuf;

    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=GSTREAMER_1_0_ROOT_MSVC_X86_64");

    let gst_root = std::env::var("GSTREAMER_1_0_ROOT_MSVC_X86_64")
        .ok()
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var("LOCALAPPDATA").ok().map(|local| {
                PathBuf::from(local)
                    .join("gstreamer")
                    .join("gstreamer")
                    .join("1.0")
                    .join("msvc_x86_64")
            })
        });

    let Some(root) = gst_root else {
        return;
    };
    let src_dir = root.join("lib").join("gstreamer-1.0");
    if !src_dir.is_dir() {
        return;
    }

    // `OUT_DIR` is `target/<profile>/build/browser-ui-<hash>/out`; 3 parents up is `target/<profile>`.
    let Some(target_dir) = std::env::var_os("OUT_DIR")
        .map(PathBuf::from)
        .and_then(|p| p.ancestors().nth(3).map(PathBuf::from))
    else {
        return;
    };

    for dll in SERVO_WINDOWS_GST_PLUGINS {
        let src = src_dir.join(dll);
        let dst = target_dir.join(dll);
        if src.is_file() && !dst.exists() {
            let _ = std::fs::copy(&src, &dst);
        }
    }
}

#[cfg(windows)]
fn embed_windows_icon() {
    use std::path::PathBuf;
    use std::process::Command;

    let manifest_dir = match std::env::var("CARGO_MANIFEST_DIR") {
        Ok(d) => PathBuf::from(d),
        Err(_) => return,
    };
    let ico_path = manifest_dir
        .ancestors()
        .nth(2)
        .map(|root| root.join("assets").join("lume-logo.ico"));
    let Some(ico_path) = ico_path.filter(|p| p.is_file()) else {
        return;
    };
    println!("cargo:rerun-if-changed={}", ico_path.display());

    let out_dir = match std::env::var_os("OUT_DIR") {
        Some(d) => PathBuf::from(d),
        None => return,
    };
    let rc_path = out_dir.join("lume_icon.rc");
    let res_path = out_dir.join("lume_icon.res");

    let escaped_ico = ico_path.to_string_lossy().replace('\\', "\\\\");
    let rc_content = format!("1 ICON \"{escaped_ico}\"\r\n");
    if std::fs::write(&rc_path, rc_content).is_err() {
        return;
    }

    let rc_exe = find_rc_exe();
    let Some(rc_exe) = rc_exe else {
        println!("cargo:warning=rc.exe not found; skipping Windows exe icon embedding");
        return;
    };

    let status = Command::new(rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_path)
        .status();

    if matches!(status, Ok(s) if s.success()) && res_path.is_file() {
        println!("cargo:rustc-link-arg-bins={}", res_path.display());
    }
}

#[cfg(windows)]
fn find_rc_exe() -> Option<std::path::PathBuf> {
    use std::path::PathBuf;
    use std::process::Command;

    if let Ok(out) = Command::new("where").arg("rc.exe").output() {
        if out.status.success() {
            if let Some(first) = String::from_utf8_lossy(&out.stdout).lines().next() {
                let p = PathBuf::from(first.trim());
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }

    let kits_bin = PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10\bin");
    if let Ok(entries) = std::fs::read_dir(&kits_bin) {
        let mut candidates: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path().join("x64").join("rc.exe"))
            .filter(|p| p.is_file())
            .collect();
        candidates.sort();
        return candidates.pop();
    }
    None
}

fn main() {
    slint_build::compile("ui/main.slint").expect("Failed to compile Slint UI");
    #[cfg(windows)]
    {
        embed_windows_icon();
        if std::env::var_os("CARGO_FEATURE_SERVO").is_some() {
            stage_gstreamer_plugins();
        }
    }
}
