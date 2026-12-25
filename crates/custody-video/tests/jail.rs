//! What a confined process cannot do. Linux only; needs ffmpeg, cat and bash.
//! Every refusal is paired with the same command running unconfined, so that a passing test
//! means the jail stopped it and not that the command was broken.
#![cfg(target_os = "linux")]

use custody_video::jail::{confine, Access};
use std::io::ErrorKind;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Two sibling folders: what the process is given, and what it is not.
fn folders(name: &str) -> (PathBuf, PathBuf) {
    let base = std::env::temp_dir().join(format!("custody-jail-{name}-{}", std::process::id()));
    let (granted, other) = (base.join("granted"), base.join("other"));
    std::fs::create_dir_all(&granted).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    (granted, other)
}

fn run(program: &str, args: &[&str], access: Option<Access>) -> Output {
    let mut command = Command::new(program);
    command.args(args);
    if let Some(access) = access {
        confine(&mut command, access).expect("this kernel can confine a process");
    }
    command.output().expect("the program starts")
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

#[test]
fn only_the_granted_files_can_be_read_or_written() {
    let (granted, other) = folders("files");
    let (mine, secret) = (granted.join("mine"), other.join("secret"));
    std::fs::write(&mine, "mine").unwrap();
    std::fs::write(&secret, "secret").unwrap();
    let writable = [granted.as_path()];
    let access = || Access {
        read: &[],
        write: &writable,
    };

    assert_eq!(run("cat", &[text(&mine)], Some(access())).stdout, b"mine");
    for outside in [text(&secret), "/etc/passwd"] {
        assert!(run("cat", &[outside], None).status.success());
        let refused = run("cat", &[outside], Some(access()));
        assert!(!refused.status.success(), "{outside} was read");
        assert!(refused.stdout.is_empty());
        assert!(String::from_utf8_lossy(&refused.stderr).contains("Permission denied"));
    }

    let planted = other.join("planted");
    let write = format!("echo x > {}", text(&planted));
    assert!(!run("bash", &["-c", &write], Some(access()))
        .status
        .success());
    assert!(!planted.exists());
    assert!(run("bash", &["-c", &write], None).status.success());
}

#[test]
fn no_connection_can_be_opened() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let shell = format!("exec 3<>/dev/tcp/127.0.0.1/{port}");
    let url = format!("http://127.0.0.1:{port}/evidence.mp4");
    let ffmpeg = ["-nostdin", "-v", "error", "-i", &url, "-f", "null", "-"];

    let refused = run("bash", &["-c", &shell], Some(Access::default()));
    assert!(!refused.status.success());
    // ffmpeg is given no protocol whitelist here: only the jail stands in its way.
    let refused = run("ffmpeg", &ffmpeg, Some(Access::default()));
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("not permitted"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        ErrorKind::WouldBlock,
        "a connection arrived"
    );

    assert!(run("bash", &["-c", &shell], None).status.success());
    listener.accept().expect("the unconfined shell connects");
}

#[test]
fn ffmpeg_cannot_open_a_file_it_was_not_given() {
    let (granted, other) = folders("ffmpeg");
    let video = other.join("other-case.mp4");
    let make = [
        "-nostdin",
        "-v",
        "error",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=64x64:duration=1",
        "-y",
        text(&video),
    ];
    assert!(run("ffmpeg", &make, None).status.success());
    let read = [
        "-nostdin",
        "-v",
        "error",
        "-i",
        text(&video),
        "-f",
        "null",
        "-",
    ];

    let refused = run(
        "ffmpeg",
        &read,
        Some(Access {
            read: &[&granted],
            write: &[],
        }),
    );
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("Permission denied"));
    let allowed = run(
        "ffmpeg",
        &read,
        Some(Access {
            read: &[&video],
            write: &[],
        }),
    );
    assert!(
        allowed.status.success(),
        "{}",
        String::from_utf8_lossy(&allowed.stderr)
    );
}
