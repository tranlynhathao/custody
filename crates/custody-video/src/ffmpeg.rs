//! Evidence files are untrusted input. ffmpeg runs as a separate process that may read one
//! local file of a known container and codec, inside limits on processor time, memory,
//! output size and wall time, and on Linux inside the jail of [`crate::jail`].

use crate::jail::{self, Access};
use anyhow::{bail, ensure, Context, Result};
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// Containers that hold their own data. Playlists and scripts, which name other files, are not here.
const FORMATS: &str = "mov,matroska,webm,avi,mpegts,mpeg,flv,asf";
const CODECS: &str =
    "h264,hevc,vp8,vp9,av1,libdav1d,mpeg4,mpeg2video,mpeg1video,mjpeg,h263,wmv3,vc1,\
aac,mp3,mp3float,mp2,mp2float,ac3,opus,vorbis,flac,pcm_s16le,pcm_s16be,pcm_u8,pcm_mulaw,pcm_alaw,adpcm_ima_wav";

pub const MAX_PIXELS: u64 = 4096 * 2304;
pub const MAX_SECONDS: f64 = 4.0 * 3600.0;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub wall: Duration,
    pub cpu_seconds: u64,
    pub memory: u64,
    pub output: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            wall: Duration::from_secs(3600),
            cpu_seconds: 7200,
            memory: 4 << 30,
            output: 8 << 30,
        }
    }
}

pub(crate) fn command(program: impl AsRef<std::ffi::OsStr>, limits: Limits) -> Command {
    let mut command = Command::new(program);
    let path = std::env::var_os("PATH").unwrap_or_default();
    command
        .env_clear()
        .env("PATH", path)
        .stdin(Stdio::null())
        .stderr(Stdio::piped());
    let set = move || {
        let limit = |resource, value: u64| {
            let r = libc::rlimit {
                rlim_cur: value as libc::rlim_t,
                rlim_max: value as libc::rlim_t,
            };
            // SAFETY: setrlimit only reads the struct it is given.
            match unsafe { libc::setrlimit(resource, &r) } {
                0 => Ok(()),
                _ => Err(std::io::Error::last_os_error()),
            }
        };
        limit(libc::RLIMIT_CPU, limits.cpu_seconds)?;
        limit(libc::RLIMIT_FSIZE, limits.output)?;
        limit(libc::RLIMIT_CORE, 0)?;
        // macOS does not enforce a limit on the address space.
        #[cfg(target_os = "linux")]
        limit(libc::RLIMIT_AS, limits.memory)?;
        Ok(())
    };
    // SAFETY: the closure runs between fork and exec and calls only setrlimit, which is async-signal-safe.
    unsafe { command.pre_exec(set) };
    command
}

/// Options that must come before `-i` for any untrusted file.
fn input(command: &mut Command, path: &Path) {
    command.args([
        "-protocol_whitelist",
        "file",
        "-format_whitelist",
        FORMATS,
        "-codec_whitelist",
        CODECS,
    ]);
    command.arg("-i").arg(path);
}

fn ffmpeg(limits: Limits) -> Command {
    let mut c = command("ffmpeg", limits);
    c.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostdin",
        "-threads",
        "2",
    ]);
    c
}

/// Lets the process read `source`, create files beside `target`, and nothing else of ours.
pub(crate) fn confine(
    command: &mut Command,
    source: &[&Path],
    target: Option<&Path>,
) -> Result<()> {
    let folder = match target {
        Some(t) => Some(t.parent().context("the target has no folder")?),
        None => None,
    };
    let write: Vec<&Path> = folder.into_iter().collect();
    jail::confine(
        command,
        Access {
            read: source,
            write: &write,
        },
    )?;
    Ok(())
}

/// Kills the process if it is still running when the time is up.
struct Watchdog(#[allow(dead_code)] mpsc::Sender<()>);

impl Watchdog {
    fn over(child: &Child, after: Duration) -> Self {
        let (done, wait) = mpsc::channel::<()>();
        let pid = child.id() as libc::pid_t;
        std::thread::spawn(move || {
            if wait.recv_timeout(after) == Err(mpsc::RecvTimeoutError::Timeout) {
                // SAFETY: kill takes plain integers; the owner of this guard has not reaped the child yet.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        });
        Self(done)
    }
}

/// A running ffmpeg. Its error text is collected so that a full pipe cannot stall it.
pub struct Process {
    name: String,
    child: Child,
    errors: Option<std::thread::JoinHandle<String>>,
    _watchdog: Watchdog,
}

impl Process {
    fn start(mut command: Command, limits: Limits) -> Result<Self> {
        let name = command.get_program().to_string_lossy().into_owned();
        let mut child = command.spawn().with_context(|| format!("start {name}"))?;
        let mut stderr = child.stderr.take().context("stderr")?;
        let errors = std::thread::spawn(move || {
            let mut kept = Vec::new();
            let mut buffer = [0; 4096];
            while let Ok(n @ 1..) = stderr.read(&mut buffer) {
                kept.extend_from_slice(&buffer[..n.min(4096usize.saturating_sub(kept.len()))]);
            }
            String::from_utf8_lossy(&kept).into_owned()
        });
        let watchdog = Watchdog::over(&child, limits.wall);
        Ok(Self {
            name,
            child,
            errors: Some(errors),
            _watchdog: watchdog,
        })
    }

    pub fn finish(mut self) -> Result<()> {
        drop(self.child.stdin.take());
        drop(self.child.stdout.take());
        let status = self.child.wait()?;
        let errors = self
            .errors
            .take()
            .and_then(|t| t.join().ok())
            .unwrap_or_default();
        ensure!(
            status.success(),
            "{} stopped ({status}): {}",
            self.name,
            errors.trim()
        );
        Ok(())
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // No effect on a process that finish() has already reaped.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(crate) fn run(command: Command, limits: Limits) -> Result<()> {
    Process::start(command, limits)?.finish()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Info {
    /// As displayed, after any rotation the file asks for.
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub seconds: f64,
    /// Whether there is a sound track at all.
    pub has_sound: bool,
    /// The first sound track, if this program can edit it.
    pub audio: Option<Audio>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Audio {
    pub rate: u32,
    pub channels: u16,
}

pub fn probe(path: &Path) -> Result<Info> {
    let limits = Limits {
        wall: Duration::from_secs(60),
        cpu_seconds: 30,
        ..Limits::default()
    };
    let mut c = command("ffprobe", limits);
    c.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-of",
        "json",
        "-show_streams",
        "-show_format",
    ]);
    input(&mut c, path);
    confine(&mut c, &[path], None)?;
    c.stdout(Stdio::piped());
    let mut process = Process::start(c, limits)?;
    let mut out = Vec::new();
    process
        .child
        .stdout
        .take()
        .context("stdout")?
        .take(1 << 20)
        .read_to_end(&mut out)?;
    process.finish()?;
    let json: serde_json::Value = serde_json::from_slice(&out)?;
    let first = |kind: &str| {
        json["streams"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|s| s["codec_type"] == kind)
    };
    let stream = first("video").context("no video stream")?;
    let has_sound = first("audio").is_some();
    let audio = first("audio").and_then(|s| {
        let rate = s["sample_rate"].as_str()?.parse().ok()?;
        let channels = u16::try_from(s["channels"].as_u64()?).ok()?;
        ((8000..=192_000).contains(&rate) && (1..=8).contains(&channels))
            .then_some(Audio { rate, channels })
    });
    let number = |v: &serde_json::Value| v.as_u64().and_then(|n| u32::try_from(n).ok());
    let (mut width, mut height) = number(&stream["width"])
        .zip(number(&stream["height"]))
        .context("no frame size")?;
    ensure!(
        width >= 2 && height >= 2 && u64::from(width) * u64::from(height) <= MAX_PIXELS,
        "frame size {width}x{height}"
    );
    let turned = stream["side_data_list"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| d["rotation"].as_i64())
        .any(|r| r.rem_euclid(180) == 90);
    if turned {
        std::mem::swap(&mut width, &mut height);
    }
    let fps = stream["avg_frame_rate"]
        .as_str()
        .and_then(|r| r.split_once('/'))
        .and_then(|(a, b)| Some(a.parse::<f64>().ok()? / b.parse::<f64>().ok()?))
        .filter(|f| f.is_finite() && *f > 0.0)
        .unwrap_or(30.0)
        .min(120.0);
    let seconds = json["format"]["duration"]
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0);
    ensure!(
        seconds <= MAX_SECONDS,
        "longer than {} hours",
        MAX_SECONDS / 3600.0
    );
    Ok(Info {
        width,
        height,
        fps,
        seconds,
        has_sound,
        audio,
    })
}

/// The first sound track as 16-bit samples, channels interleaved, starting with the video. `each`
/// is given them in pieces that hold whole frames (one sample for every channel).
pub fn samples(
    source: &Path,
    audio: Audio,
    limits: Limits,
    mut each: impl FnMut(&mut [i16]) -> Result<()>,
) -> Result<()> {
    let mut c = ffmpeg(limits);
    input(&mut c, source);
    // Gaps and a late start become silence, so that sample n is at n / rate seconds.
    c.args(["-map", "0:a:0", "-af", "aresample=async=1:first_pts=0"]);
    c.args(["-f", "s16le", "-ar", &audio.rate.to_string()]);
    c.args(["-ac", &audio.channels.to_string(), "pipe:1"])
        .stdout(Stdio::piped());
    confine(&mut c, &[source], None)?;
    let mut process = Process::start(c, limits)?;
    let mut out = process.child.stdout.take().context("stdout")?;
    let frame = 2 * usize::from(audio.channels);
    let mut bytes = vec![0; frame * 4096];
    let mut piece = Vec::with_capacity(bytes.len() / 2);
    let mut filled = 0;
    loop {
        let n = out.read(&mut bytes[filled..])?;
        filled += n;
        if filled == bytes.len() || n == 0 {
            piece.clear();
            piece.extend(
                bytes[..filled - filled % frame]
                    .chunks_exact(2)
                    .map(|b| i16::from_le_bytes([b[0], b[1]])),
            );
            each(&mut piece)?;
            filled = 0;
        }
        if n == 0 {
            break;
        }
    }
    drop(out);
    process.finish()
}

/// A smaller H.264 copy for the player, without the metadata of the original.
pub fn preview(source: &Path, target: &Path, limits: Limits) -> Result<()> {
    let mut c = ffmpeg(limits);
    input(&mut c, source);
    c.args([
        "-map",
        "0:v:0",
        "-map",
        "0:a:0?",
        "-map_metadata",
        "-1",
        "-vf",
        "scale=-2:'min(480,ih)'",
    ]);
    c.args([
        "-c:v", "libx264", "-preset", "veryfast", "-crf", "28", "-pix_fmt", "yuv420p",
    ]);
    c.args([
        "-c:a",
        "aac",
        "-b:a",
        "96k",
        "-movflags",
        "+faststart",
        "-f",
        "mp4",
        "-y",
    ])
    .arg(target);
    confine(&mut c, &[source], Some(target))?;
    run(c, limits)
}

pub fn thumbnail(source: &Path, target: &Path, limits: Limits) -> Result<()> {
    let mut c = ffmpeg(limits);
    input(&mut c, source);
    c.args([
        "-map",
        "0:v:0",
        "-frames:v",
        "1",
        "-vf",
        "scale=320:-2",
        "-map_metadata",
        "-1",
        "-f",
        "image2",
        "-y",
    ])
    .arg(target);
    confine(&mut c, &[source], Some(target))?;
    run(c, limits)
}

/// Decoded BGR frames of exactly `width` x `height` at a constant `fps`.
pub struct Frames {
    process: Process,
    out: ChildStdout,
    bytes: usize,
}

impl Frames {
    pub fn open(source: &Path, width: u32, height: u32, fps: f64, limits: Limits) -> Result<Self> {
        let mut c = ffmpeg(limits);
        input(&mut c, source);
        c.args([
            "-map",
            "0:v:0",
            "-vf",
            &format!("fps={fps},scale={width}:{height}"),
        ]);
        c.args(["-f", "rawvideo", "-pix_fmt", "bgr24", "pipe:1"])
            .stdout(Stdio::piped());
        confine(&mut c, &[source], None)?;
        let mut process = Process::start(c, limits)?;
        let out = process.child.stdout.take().context("stdout")?;
        Ok(Self {
            process,
            out,
            bytes: width as usize * height as usize * 3,
        })
    }

    /// Fills `frame`; false at the end of the video.
    pub fn next_into(&mut self, frame: &mut Vec<u8>) -> Result<bool> {
        frame.resize(self.bytes, 0);
        let mut filled = 0;
        while filled < self.bytes {
            match self.out.read(&mut frame[filled..])? {
                0 if filled == 0 => return Ok(false),
                0 => bail!("the last frame is cut short"),
                n => filled += n,
            }
        }
        Ok(true)
    }

    pub fn finish(self) -> Result<()> {
        self.process.finish()
    }
}

/// Where the sound of an encoded video comes from.
#[derive(Clone, Copy)]
pub enum Sound<'a> {
    /// The first sound track of an evidence file, re-encoded.
    Of(&'a Path),
    /// Samples written by this program, kept exactly: a lossy codec would smear what is around a
    /// silenced stretch into it.
    Samples(&'a Path, Audio),
}

/// Encodes frames written to it, with `sound` and no metadata of the original.
pub struct Encoder {
    process: Process,
    into: ChildStdin,
}

impl Encoder {
    pub fn open(
        target: &Path,
        sound: Sound,
        width: u32,
        height: u32,
        fps: f64,
        limits: Limits,
    ) -> Result<Self> {
        let mut c = ffmpeg(limits);
        c.args([
            "-f",
            "rawvideo",
            "-pix_fmt",
            "bgr24",
            "-s",
            &format!("{width}x{height}"),
            "-r",
            &fps.to_string(),
        ]);
        c.args(["-i", "pipe:0"]);
        let (audio_from, codec) = match sound {
            Sound::Of(path) => {
                input(&mut c, path);
                (path, "aac")
            }
            Sound::Samples(path, audio) => {
                c.args(["-protocol_whitelist", "file", "-f", "s16le"]);
                c.args(["-ar", &audio.rate.to_string()]);
                c.args(["-ac", &audio.channels.to_string(), "-i"]).arg(path);
                (path, "flac")
            }
        };
        c.args([
            "-map",
            "0:v:0",
            "-map",
            "1:a:0?",
            "-map_metadata",
            "-1",
            "-map_chapters",
            "-1",
        ]);
        c.args([
            "-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-pix_fmt", "yuv420p",
        ]);
        // FLAC in MP4 is still marked experimental by older releases of ffmpeg.
        c.args(["-c:a", codec, "-strict", "experimental"]);
        c.args(["-movflags", "+faststart", "-f", "mp4", "-y"])
            .arg(target);
        c.stdin(Stdio::piped());
        confine(&mut c, &[audio_from], Some(target))?;
        let mut process = Process::start(c, limits)?;
        let into = process.child.stdin.take().context("stdin")?;
        Ok(Self { process, into })
    }

    pub fn write(&mut self, frame: &[u8]) -> Result<()> {
        self.into.write_all(frame).context("ffmpeg stopped reading")
    }

    pub fn finish(self) -> Result<()> {
        drop(self.into);
        self.process.finish()
    }
}
