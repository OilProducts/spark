use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=SPARK_REQUIRE_BUILT_FRONTEND");

    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let frontend_dist = manifest_dir.join("../../apps/spark-gpui/dist");
    let require_built_frontend = env::var("SPARK_REQUIRE_BUILT_FRONTEND")
        .ok()
        .map(|value| {
            let trimmed = value.trim();
            trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false);
    let has_index = frontend_dist.join("index.html").is_file();
    if require_built_frontend && (!has_index || !has_web_bundle(&frontend_dist.join("assets"))) {
        panic!(
            "SPARK_REQUIRE_BUILT_FRONTEND requires index.html and hashed GPUI JS and Wasm bundles in {}. \
             Run bash apps/spark-gpui/package-web.sh before compiling.",
            frontend_dist.display()
        );
    }
    let frontend_embed_dir = if has_index {
        frontend_dist
    } else {
        // Cargo reruns on every build while a watched path is missing.
        let _ = fs::create_dir_all(&frontend_dist);
        write_fallback_frontend_dist(&manifest_dir)
    };

    println!(
        "cargo:rustc-env=SPARK_FRONTEND_DIST_DIR={}",
        frontend_embed_dir.display()
    );

    for path in [
        "../../apps/spark-gpui/dist",
        "../../apps/spark-gpui/icons/128x128@2x.png",
        "assets/guides",
        "assets/skills",
    ] {
        println!("cargo:rerun-if-changed={path}");
    }
}

fn has_web_bundle(assets: &Path) -> bool {
    let Ok(files) = fs::read_dir(assets) else {
        return false;
    };
    let mut js = false;
    let mut wasm = false;
    for file in files {
        let file = file.expect("read web asset");
        let name = file.file_name();
        let Some(name) = name.to_str().and_then(|s| s.strip_prefix("spark-")) else {
            continue;
        };
        let Some((hash, suffix)) = name.split_at_checked(12) else {
            continue;
        };
        if hash.bytes().all(|b| b.is_ascii_hexdigit()) && file.path().is_file() {
            js |= suffix == ".js";
            wasm |= suffix == "_bg.wasm";
        }
    }
    js && wasm
}

fn write_fallback_frontend_dist(manifest_dir: &Path) -> PathBuf {
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("out dir"));
    let fallback_root = out_dir.join("frontend-dist-fallback");
    let assets_dir = fallback_root.join("assets");
    fs::create_dir_all(&assets_dir).expect("fallback asset dir");
    fs::write(
        fallback_root.join("index.html"),
        "<!doctype html><html lang=\"en\"><title>Spark</title>\
         <p>Web UI unavailable. Run bash apps/spark-gpui/package-web.sh before compiling.</p></html>",
    )
    .expect("fallback index");
    fs::copy(
        manifest_dir.join("../../apps/spark-gpui/icons/128x128@2x.png"),
        assets_dir.join("spark-app-icon.png"),
    )
    .expect("fallback favicon");
    fallback_root
}
