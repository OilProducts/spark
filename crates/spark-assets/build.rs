use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=SPARK_REQUIRE_BUILT_FRONTEND");

    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let frontend_dist = manifest_dir.join("../../frontend/dist");
    let require_built_frontend = env::var("SPARK_REQUIRE_BUILT_FRONTEND")
        .ok()
        .map(|value| {
            let trimmed = value.trim();
            trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false);
    let frontend_embed_dir = if frontend_dist.join("index.html").is_file() {
        frontend_dist
    } else if require_built_frontend {
        panic!(
            "SPARK_REQUIRE_BUILT_FRONTEND is set, but {} is missing. \
             Run `npm --prefix frontend run build` before compiling.",
            frontend_dist.join("index.html").display()
        );
    } else {
        write_fallback_frontend_dist(&manifest_dir)
    };

    println!(
        "cargo:rustc-env=SPARK_FRONTEND_DIST_DIR={}",
        frontend_embed_dir.display()
    );

    for path in [
        "../../frontend/dist",
        "../../frontend/dist/index.html",
        "../../frontend/index.html",
        "../../frontend/public/assets/spark-app-icon.png",
        "assets/flows",
        "assets/guides",
        "assets/skills",
        "assets/playbooks",
        "assets/roles",
        "assets/model-profiles",
    ] {
        println!("cargo:rerun-if-changed={path}");
    }
}

fn write_fallback_frontend_dist(manifest_dir: &Path) -> PathBuf {
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("out dir"));
    let fallback_root = out_dir.join("frontend-dist-fallback");
    let assets_dir = fallback_root.join("assets");
    fs::create_dir_all(&assets_dir).expect("fallback asset dir");
    fs::write(
        fallback_root.join("index.html"),
        concat!(
            "<!doctype html>\n",
            "<html lang=\"en\">\n",
            "  <head>\n",
            "    <meta charset=\"UTF-8\" />\n",
            "    <link rel=\"icon\" type=\"image/png\" href=\"/assets/spark-app-icon.png\" />\n",
            "    <link rel=\"shortcut icon\" type=\"image/png\" href=\"/favicon.ico\" />\n",
            "    <meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\" />\n",
            "    <title>Spark</title>\n",
            "  </head>\n",
            "  <body>\n",
            "    <div id=\"root\"></div>\n",
            "  </body>\n",
            "</html>\n",
        ),
    )
    .expect("fallback index");
    fs::copy(
        manifest_dir.join("../../frontend/public/assets/spark-app-icon.png"),
        assets_dir.join("spark-app-icon.png"),
    )
    .expect("fallback favicon");
    fallback_root
}
