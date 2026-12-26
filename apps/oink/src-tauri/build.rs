fn main() {
    println!("cargo:rerun-if-env-changed=OINK_RELEASE_VERSION");
    println!("cargo:rerun-if-env-changed=OINK_RELEASE_BUILD");
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "macos" && target_os != "windows" {
        return;
    }
    #[cfg(any(target_os = "macos", windows))]
    if target_os == "windows" {
        #[cfg(windows)]
        {
            println!("cargo:rerun-if-changed=native/package-drop-windows.cpp");
            println!("cargo:rerun-if-changed=native/package-drop-windows.h");
            cc::Build::new()
                .cpp(true)
                // Keep the receiver standalone on clean Windows installations;
                // C++ containers must not add an MSVCP140.dll prerequisite.
                .static_crt(true)
                .file("native/package-drop-windows.cpp")
                .flag("/std:c++17")
                .compile("oink-package-drop");
            for library in ["ole32", "shell32", "comctl32", "user32", "uuid"] {
                println!("cargo:rustc-link-lib={library}");
            }
        }
        // Link the same Common Controls v6 manifest into every executable,
        // including libtest harnesses. Tauri's binary-only .res manifest leaves
        // library unit tests loading v5, which lacks TaskDialogIndirect and
        // fails before the harness runs on Windows 11 (0xc0000139).
        let manifest =
            std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("windows-app-manifest.xml");
        println!("cargo:rerun-if-changed={}", manifest.display());
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg=/MANIFESTINPUT:{}", manifest.display());
        // Avoid a second manifest resource; icons and other Tauri resources
        // remain generated normally. The product's dependency stays identical.
        tauri_build::try_build(
            tauri_build::Attributes::new()
                .windows_attributes(tauri_build::WindowsAttributes::new_without_app_manifest()),
        )
        .expect("build Windows UI resources");
    } else {
        #[cfg(target_os = "macos")]
        if target_os == "macos" {
            build_title_touch();
        }
        tauri_build::build();
    }
}

#[cfg(target_os = "macos")]
fn build_title_touch() {
    use std::{env, path::PathBuf, process::Command};

    let source = "native/TitleTouch.swift";
    println!("cargo:rerun-if-changed={source}");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").unwrap().as_str() {
        "aarch64" => "arm64",
        "x86_64" => "x86_64",
        other => panic!("unsupported macOS architecture {other}"),
    };
    let target = format!("{arch}-apple-macosx14.2");
    let swiftc = Command::new("xcrun").args(["--find", "swiftc"]).output().unwrap();
    assert!(swiftc.status.success(), "find Swift compiler");
    let compiler = PathBuf::from(String::from_utf8(swiftc.stdout).unwrap().trim());
    let sdk = Command::new("xcrun")
        .args(["--sdk", "macosx", "--show-sdk-path"])
        .output()
        .unwrap();
    assert!(sdk.status.success(), "find macOS SDK");
    let sdk = String::from_utf8(sdk.stdout).unwrap();
    let sdk = sdk.trim();
    let status = Command::new(&compiler)
        .args([
            "-swift-version",
            "5",
            "-parse-as-library",
            "-O",
            "-sdk",
            sdk,
            "-target",
            &target,
            "-emit-library",
            "-static",
            "-module-name",
            "OinkTitleTouch",
            source,
            "-o",
        ])
        .arg(out.join("libOinkTitleTouch.a"))
        .status()
        .expect("compile macOS title touch gesture");
    assert!(status.success(), "compile macOS title touch gesture");
    let runtime = compiler.parent().unwrap().join("../lib/swift/macosx");
    println!("cargo:rustc-link-search=native={}", runtime.display());
    println!("cargo:rustc-link-search=native={sdk}/usr/lib/swift");
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=OinkTitleTouch");
}
