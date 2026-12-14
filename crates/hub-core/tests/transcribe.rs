use std::fs;
use std::io::{BufRead, BufReader, Cursor, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::process::Command;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use hub_core::transcribe::{DownloadSource, ModelChoice, Transcriber};
use sha2::{Digest, Sha256};
use tempfile::tempdir_in;

const MODEL: &[u8] = b"synthetic ggml model";
const MODEL_NAME: &str = "ggml-base.en-q5_1.bin";

fn binary_archive() -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in [
        ("Release/whisper-cli.exe", &b"fake CLI"[..]),
        ("Release/whisper.dll", &b"fake DLL"[..]),
        ("Release/whisper-bench.exe", &b"ignored"[..]),
    ] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn source(url: String, bytes: &[u8]) -> DownloadSource {
    DownloadSource {
        url,
        size: bytes.len() as u64,
        sha256: hex::encode(Sha256::digest(bytes)),
    }
}

fn serve_downloads(responses: Vec<(&'static str, Vec<u8>, usize)>) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let worker = thread::spawn(move || {
        for (path, body, advertised_length) in responses {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(socket);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line.trim_end(), format!("GET /{path} HTTP/1.1"));
            loop {
                line.clear();
                let len = reader.read_line(&mut line).unwrap();
                if len == 0 || line == "\r\n" {
                    break;
                }
            }
            let mut socket = reader.into_inner();
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: {advertised_length}\r\nConnection: close\r\n\r\n").unwrap();
            socket.write_all(&body).unwrap();
        }
    });
    (base, worker)
}

#[test]
fn plan_lists_missing_with_sizes() {
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    for (choice, model, size) in [
        (ModelChoice::BaseEnQ5, MODEL_NAME, 59_721_011),
        (ModelChoice::TinyEnQ5, "ggml-tiny.en-q5_1.bin", 32_166_155),
    ] {
        let transcriber = Transcriber::new(dir.path(), choice);
        assert!(!transcriber.is_installed());
        let plan = transcriber.install_plan();
        assert_eq!(plan.items.len(), 2);
        assert_eq!(
            plan.items[0].1,
            "https://github.com/ggml-org/whisper.cpp/releases/download/b5907/whisper-bin-x64.zip"
        );
        assert_eq!(plan.items[0].2, 9_168_428);
        assert_eq!(
            plan.items[1].1,
            format!("https://huggingface.co/ggerganov/whisper.cpp/resolve/main/{model}")
        );
        assert_eq!(plan.items[1].2, size);
        assert!(plan.items.iter().all(|(what, _, _)| !what.is_empty()));
    }
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn install_verifies_checksum() {
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let binary = binary_archive();
    let total = (binary.len() + MODEL.len()) as u64;
    let (base, worker) = serve_downloads(vec![
        ("binary.zip", binary.clone(), binary.len()),
        ("model.bin", MODEL.to_vec(), MODEL.len()),
    ]);
    let transcriber = Transcriber::with_sources(
        dir.path(),
        ModelChoice::BaseEnQ5,
        source(format!("{base}/binary.zip"), &binary),
        source(format!("{base}/model.bin"), MODEL),
    );
    let mut progress = Vec::new();
    transcriber
        .install(&mut |done, total| progress.push((done, total)))
        .unwrap();
    worker.join().unwrap();
    assert!(transcriber.is_installed());
    assert!(transcriber.install_plan().items.is_empty());
    assert_eq!(progress.last(), Some(&(total, total)));
    assert!(progress
        .iter()
        .all(|&(done, size)| done <= size && size == total));
    assert!(progress.windows(2).all(|pair| pair[0].0 <= pair[1].0));
    let models = dir.path().join("models");
    assert_eq!(fs::read(models.join(MODEL_NAME)).unwrap(), MODEL);
    assert_eq!(
        fs::read(models.join("bin/whisper-cli.exe")).unwrap(),
        b"fake CLI"
    );
    assert_eq!(
        fs::read(models.join("bin/whisper.dll")).unwrap(),
        b"fake DLL"
    );
    assert!(!models.join("bin/whisper-bench.exe").exists());
    assert!(transcriber.install(&mut |_, _| {}).is_ok());
}

#[test]
fn bad_checksum_leaves_nothing() {
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let binary = binary_archive();
    let mut altered = MODEL.to_vec();
    altered[0] ^= 1;
    let (base, worker) = serve_downloads(vec![
        ("binary.zip", binary.clone(), binary.len()),
        ("model.bin", altered, MODEL.len()),
    ]);
    let transcriber = Transcriber::with_sources(
        dir.path(),
        ModelChoice::BaseEnQ5,
        source(format!("{base}/binary.zip"), &binary),
        source(format!("{base}/model.bin"), MODEL),
    );
    let err = transcriber.install(&mut |_, _| {}).unwrap_err();
    worker.join().unwrap();
    assert!(err.to_string().contains("checksum"));
    assert!(!transcriber.is_installed());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn interrupted_download_cleans_part() {
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let binary = binary_archive();
    let (base, worker) = serve_downloads(vec![
        ("binary.zip", binary.clone(), binary.len()),
        ("model.bin", MODEL[..4].to_vec(), MODEL.len()),
    ]);
    let transcriber = Transcriber::with_sources(
        dir.path(),
        ModelChoice::BaseEnQ5,
        source(format!("{base}/binary.zip"), &binary),
        source(format!("{base}/model.bin"), MODEL),
    );
    let err = transcriber.install(&mut |_, _| {}).unwrap_err();
    worker.join().unwrap();
    assert!(err.to_string().contains(MODEL_NAME));
    assert!(!transcriber.is_installed());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn transcribe_uses_cli() {
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let models = dir.path().join("models");
    let bin = models.join("bin");
    fs::create_dir_all(&bin).unwrap();
    fs::write(models.join(MODEL_NAME), MODEL).unwrap();
    let wav = dir.path().join("voice note.wav");
    fs::write(&wav, b"synthetic WAV").unwrap();
    let fixture = dir.path().join("fake_cli.rs");
    fs::write(
        &fixture,
        r#"
        use std::path::Path;
        fn main() {
            let args: Vec<_> = std::env::args().skip(1).collect();
            assert_eq!(args.len(), 7);
            assert_eq!(args[0], "-m");
            assert!(Path::new(&args[1]).ends_with("models/ggml-base.en-q5_1.bin"));
            assert_eq!(std::fs::read(&args[1]).unwrap(), b"synthetic ggml model");
            assert_eq!(args[2], "-f");
            assert!(Path::new(&args[3]).ends_with("voice note.wav"));
            assert_eq!(std::fs::read(&args[3]).unwrap(), b"synthetic WAV");
            assert_eq!(&args[4..], ["-nt", "-l", "en"]);
            println!("  Sleeves clip when I wave.  ");
        }
    "#,
    )
    .unwrap();
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let compiled = Command::new(rustc)
        .arg(&fixture)
        .arg("-o")
        .arg(bin.join("whisper-cli.exe"))
        .output()
        .unwrap();
    assert!(
        compiled.status.success(),
        "{}",
        String::from_utf8_lossy(&compiled.stderr)
    );

    let transcriber = Transcriber::with_sources(
        dir.path(),
        ModelChoice::BaseEnQ5,
        source("http://127.0.0.1/binary.zip".into(), b""),
        source("http://127.0.0.1/model.bin".into(), MODEL),
    );
    assert_eq!(
        transcriber.transcribe(&wav).unwrap(),
        "Sleeves clip when I wave."
    );
}
