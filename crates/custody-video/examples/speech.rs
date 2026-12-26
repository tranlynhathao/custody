//! The product's transcription, suggestions and muting, run over many files for
//! `bench/speech/measure.py`.
//!
//!     speech write WHISPER MODEL OUT_DIR FILE...   # OUT_DIR/<name>.json for each file
//!     speech mute JOBS.json                        # [{"input","output","spans":[[from,to]]}]

use anyhow::{bail, Context, Result};
use custody_video::ffmpeg::Limits;
use custody_video::redact;
use custody_video::speech::{self, Transcriber};
use custody_video::track::{Regions, Span};
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
struct Job {
    input: PathBuf,
    output: PathBuf,
    spans: Vec<(f64, f64)>,
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("write") => {
            let mut path = || args.next().map(PathBuf::from).context("too few arguments");
            let transcriber = Transcriber {
                program: path()?.canonicalize()?,
                model: path()?.canonicalize()?,
            };
            let out = path()?;
            std::fs::create_dir_all(&out)?;
            for file in args.map(PathBuf::from) {
                let scratch = out.join("scratch");
                std::fs::create_dir_all(&scratch)?;
                let words = transcriber
                    .words(
                        &file.canonicalize()?,
                        &scratch.canonicalize()?,
                        Limits::default(),
                    )
                    .with_context(|| file.display().to_string())?;
                let said = serde_json::json!({
                    "words": words,
                    "suggestions": speech::suggest(&words),
                    "pad": [speech::PAD_BEFORE, speech::PAD_AFTER],
                });
                let name = file.file_stem().context("a file without a name")?;
                let target = out.join(Path::new(name).with_extension("json"));
                std::fs::write(target, serde_json::to_vec(&said)?)?;
            }
        }
        Some("mute") => {
            let jobs = args.next().context("too few arguments")?;
            let jobs: Vec<Job> = serde_json::from_slice(&std::fs::read(jobs)?)?;
            for job in jobs {
                let sound = job
                    .spans
                    .iter()
                    .map(|&(from, to)| Span {
                        from,
                        to,
                        beep: false,
                    })
                    .collect();
                let regions = Regions {
                    tracks: Vec::new(),
                    sound,
                };
                let input = job.input.canonicalize()?;
                redact::render(&input, &job.output, &regions, Limits::default())?;
            }
        }
        _ => bail!("write WHISPER MODEL OUT_DIR FILE... or mute JOBS.json"),
    }
    Ok(())
}
