//! Builds the Dashboard's front end: type-checks the TypeScript app, bundles it with Preact into
//! one file, and writes it and the stylesheet gzipped under content-hashed names, plus
//! `assets.rs` for the Dashboard to include. Preact is the only code taken from outside this
//! repository, and it comes from `KATABATIC_PREACT`, never from a package registry.

use std::env;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "src/bin/katabatic-dashboard/style.rs"]
#[allow(dead_code)]
mod style;

const APP_DIR: &str = "src/bin/katabatic-dashboard/app";

const WHERE_TO_BUILD: &str =
    "Build inside the flake's development shell (`nix develop`), or with `nix build`.";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={APP_DIR}");
    println!("cargo:rerun-if-changed=src/bin/katabatic-dashboard/style.rs");
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed=Cargo.lock");
    println!("cargo:rerun-if-env-changed=KATABATIC_PREACT");

    let out = PathBuf::from(env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    let app = fs::canonicalize(APP_DIR).expect("the app directory");
    let preact = preact_root();

    type_check(&out, &app, &preact);
    let app_bundle = bundle(&out, &app, &preact, "main.tsx", "esm");
    // A classic script, so the page can run it blocking in the head; nothing else is in it.
    let first_frame = bundle(&out, &app, &preact, "first-frame.ts", "iife");
    println!(
        "cargo:rustc-env=KATABATIC_BUILD={}",
        build_identity(&[&app_bundle, &first_frame])
    );

    let assets = [
        (
            "APP",
            "app",
            "js",
            "text/javascript; charset=utf-8",
            app_bundle,
        ),
        (
            "FIRST_FRAME",
            "first-frame",
            "js",
            "text/javascript; charset=utf-8",
            first_frame,
        ),
        (
            "STYLESHEET",
            "style",
            "css",
            "text/css; charset=utf-8",
            style::STYLE.as_bytes().to_vec(),
        ),
    ];
    let mut generated = String::from(
        "pub struct Asset {\n    pub path: &'static str,\n    pub content_type: &'static str,\n    \
         pub raw: &'static [u8],\n    pub gzip: &'static [u8],\n}\n",
    );
    for (constant, stem, extension, content_type, raw) in assets {
        let name = format!("{stem}-{:016x}.{extension}", fnv1a(&raw));
        fs::write(out.join(&name), &raw).expect("write the asset");
        // -n leaves out the name and time, so the same bytes always compress the same.
        let gzip = run(
            "gzip",
            Command::new("gzip")
                .args(["-9", "-n", "-c"])
                .arg(out.join(&name)),
        );
        fs::write(out.join(format!("{name}.gz")), &gzip).expect("write the gzipped asset");
        generated += &format!(
            "pub const {constant}: Asset = Asset {{\n    path: \"/assets/{name}\",\n    \
             content_type: {content_type:?},\n    raw: include_bytes!({raw_path:?}),\n    \
             gzip: include_bytes!({gzip_path:?}),\n}};\n",
            raw_path = out.join(&name),
            gzip_path = out.join(format!("{name}.gz")),
        );
    }
    fs::write(out.join("assets.rs"), generated).expect("write assets.rs");
}

fn preact_root() -> PathBuf {
    let Some(root) = env::var_os("KATABATIC_PREACT") else {
        panic!(
            "KATABATIC_PREACT is not set: it names the directory of the unpacked Preact package. {WHERE_TO_BUILD}"
        );
    };
    let root = PathBuf::from(root);
    if !root.join("package.json").is_file() {
        panic!(
            "KATABATIC_PREACT={} holds no package.json, so it is not an unpacked Preact package. {WHERE_TO_BUILD}",
            root.display()
        );
    }
    fs::canonicalize(root).expect("KATABATIC_PREACT")
}

/// `paths` carries Preact's location, since TypeScript 7 no longer has `baseUrl` to resolve it from.
fn type_check(out: &Path, app: &Path, preact: &Path) {
    let (app, preact) = (app.display(), preact.display());
    let config = serde_json::json!({
        "extends": format!("{app}/tsconfig.json"),
        "compilerOptions": {
            "paths": { "preact": [preact.to_string()], "preact/*": [format!("{preact}/*")] }
        },
        "include": [format!("{app}/**/*.ts"), format!("{app}/**/*.tsx")],
    });
    let config = serde_json::to_string_pretty(&config).expect("serialize the tsconfig");
    let config_path = out.join("tsconfig.json");
    fs::write(&config_path, config).expect("write the tsconfig");
    run(
        "tsc",
        Command::new("tsc")
            .args(["--noEmit", "-p"])
            .arg(&config_path),
    );
}

fn bundle(out: &Path, app: &Path, preact: &Path, entry: &str, format: &str) -> Vec<u8> {
    let metafile = out.join(format!("{entry}-inputs.json"));
    let outfile = out.join(format!("{entry}.js"));
    run(
        "esbuild",
        Command::new("esbuild")
            .arg(app.join(entry))
            .args([
                "--bundle",
                &format!("--format={format}"),
                "--minify",
                "--target=es2022",
                "--legal-comments=none",
            ])
            .args([
                "--jsx=automatic",
                "--jsx-import-source=preact",
                "--log-level=warning",
            ])
            .arg(format!("--alias:preact={}", preact.display()))
            .arg(format!("--metafile={}", metafile.display()))
            .arg(format!("--outfile={}", outfile.display())),
    );
    let inputs = fs::read_to_string(&metafile).expect("esbuild's metafile");
    let inputs: serde_json::Value =
        serde_json::from_str(&inputs).expect("esbuild's metafile is JSON");
    for input in inputs["inputs"]
        .as_object()
        .expect("metafile inputs")
        .keys()
    {
        let input =
            fs::canonicalize(input).unwrap_or_else(|e| panic!("bundled input {input}: {e}"));
        assert!(
            input.starts_with(app) || input.starts_with(preact),
            "the bundle takes {} from outside the app and Preact",
            input.display()
        );
    }
    fs::read(outfile).expect("the bundle")
}

/// The command's stdout; a failure panics with everything the tool said, so a type error shows.
fn run(tool: &str, command: &mut Command) -> Vec<u8> {
    let output = command.output().unwrap_or_else(|e| not_run(tool, &e));
    if !output.status.success() {
        panic!(
            "{tool} failed ({}):\n{}{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    output.stdout
}

fn not_run(tool: &str, error: &std::io::Error) -> ! {
    if error.kind() == ErrorKind::NotFound {
        panic!("`{tool}` is not on the PATH. {WHERE_TO_BUILD}");
    }
    panic!("could not run `{tool}`: {error}");
}

/// FNV-1a, 64-bit. Written out because `DefaultHasher` may change between Rust releases, and
/// these names must stay the same for the same bytes.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// Names this build for the `X-Katabatic-Build` header: it changes with any input of the
/// program, and is the same for the same inputs (no clock, no git revision, which a Nix build
/// lacks). The bundles are hashed as built, so they carry Preact, which lives outside `src`.
fn build_identity(bundles: &[&[u8]]) -> String {
    let mut files = vec![
        PathBuf::from("build.rs"),
        PathBuf::from("Cargo.toml"),
        PathBuf::from("Cargo.lock"),
    ];
    source_files(Path::new("src"), &mut files);
    files.sort();
    let mut bytes = Vec::new();
    for file in files {
        let contents = fs::read(&file).unwrap_or_else(|e| panic!("read {}: {e}", file.display()));
        // Path and length keep a byte moving from one file into the next from going unseen.
        bytes.extend(file.to_string_lossy().as_bytes());
        bytes.extend(contents.len().to_le_bytes());
        bytes.extend(contents);
    }
    // The same source built by another compiler is another program.
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    bytes.extend(run("rustc", Command::new(rustc).arg("-vV")));
    for bundle in bundles {
        bytes.extend(bundle.len().to_le_bytes());
        bytes.extend(*bundle);
    }
    format!("{:016x}", fnv1a(&bytes))
}

fn source_files(dir: &Path, files: &mut Vec<PathBuf>) {
    let entries = fs::read_dir(dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            source_files(&path, files);
        } else {
            files.push(path);
        }
    }
}
