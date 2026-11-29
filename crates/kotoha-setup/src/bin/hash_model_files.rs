//! `hash-model-files`: prints the `files` / `size_mb` manifest fragment for a converted model.
//!
//! ```text
//! cargo run -p kotoha-setup --bin hash-model-files -- <model-dir> --base-url <https-url>
//! ```
//!
//! The output is pasted into the matching entry of `crates/kotoha-core/assets/model-catalog.json`
//! once the files are hosted at `<https-url>/<path>` (see the release procedure in `DESIGN.md`).

use std::path::PathBuf;
use std::process::ExitCode;

use kotoha_setup::{hash_model_dir, render_manifest_entry};

const USAGE: &str = "usage: hash-model-files <model-dir> --base-url <https-url>";

fn main() -> ExitCode {
    let mut dir: Option<PathBuf> = None;
    let mut base_url: Option<String> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--base-url" => base_url = args.next(),
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            _ if dir.is_none() && !arg.starts_with('-') => dir = Some(PathBuf::from(arg)),
            _ => {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
        }
    }
    let (Some(dir), Some(base_url)) = (dir, base_url) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };

    match hash_model_dir(&dir, &base_url).and_then(|entry| render_manifest_entry(&entry)) {
        Ok(json) => {
            print!("{json}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("hash-model-files: {err}");
            ExitCode::FAILURE
        }
    }
}
