use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::path::{self, Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::{Error, Result};

const CLI: &str = "whisper-cli.exe";
const ARCHIVE: &str = "whisper-bin-x64.zip";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelChoice {
    BaseEnQ5,
    TinyEnQ5,
}

impl ModelChoice {
    pub fn filename(self) -> &'static str {
        match self {
            Self::BaseEnQ5 => "ggml-base.en-q5_1.bin",
            Self::TinyEnQ5 => "ggml-tiny.en-q5_1.bin",
        }
    }
}

pub struct InstallPlan {
    pub items: Vec<(String, String, u64)>,
}

pub struct DownloadSource {
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

pub struct Transcriber {
    models: PathBuf,
    choice: ModelChoice,
    binary: DownloadSource,
    model: DownloadSource,
}

impl Transcriber {
    pub fn model_choice(&self) -> ModelChoice {
        self.choice
    }

    pub fn new(data_dir: &Path, choice: ModelChoice) -> Self {
        let binary = DownloadSource {
            url: "https://github.com/ggml-org/whisper.cpp/releases/download/b5907/whisper-bin-x64.zip".into(),
            size: 9_168_428,
            sha256: "ecca07b277d943e9b9f4712856a144b857271a6b333104e511e1988e80db582b".into(),
        };
        let (size, sha256) = match choice {
            ModelChoice::BaseEnQ5 => (
                59_721_011,
                "4baf70dd0d7c4247ba2b81fafd9c01005ac77c2f9ef064e00dcf195d0e2fdd2f",
            ),
            ModelChoice::TinyEnQ5 => (
                32_166_155,
                "c77c5766f1cef09b6b7d47f21b546cbddd4157886b3b5d6d4f709e91e66c7c2b",
            ),
        };
        let model = DownloadSource {
            url: format!(
                "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/{}",
                choice.filename()
            ),
            size,
            sha256: sha256.into(),
        };
        Self::with_sources(data_dir, choice, binary, model)
    }

    /// Supply a binary archive and model with their expected sizes and hashes.
    pub fn with_sources(
        data_dir: &Path,
        choice: ModelChoice,
        binary: DownloadSource,
        model: DownloadSource,
    ) -> Self {
        Self {
            models: data_dir.join("models"),
            choice,
            binary,
            model,
        }
    }

    fn cli_path(&self) -> PathBuf {
        self.models.join("bin").join(CLI)
    }

    fn model_path(&self) -> PathBuf {
        self.models.join(self.choice.filename())
    }

    fn has_model(&self) -> bool {
        fs::metadata(self.model_path())
            .is_ok_and(|meta| meta.is_file() && meta.len() == self.model.size)
    }

    pub fn is_installed(&self) -> bool {
        self.cli_path().is_file() && self.has_model()
    }

    pub fn install_plan(&self) -> InstallPlan {
        let mut items = Vec::new();
        if !self.cli_path().is_file() {
            items.push((
                "whisper.cpp CPU binary".into(),
                self.binary.url.clone(),
                self.binary.size,
            ));
        }
        if !self.has_model() {
            items.push((
                self.choice.filename().into(),
                self.model.url.clone(),
                self.model.size,
            ));
        }
        InstallPlan { items }
    }

    pub fn install(&self, progress: &mut dyn FnMut(u64, u64)) -> Result<()> {
        let needs_binary = !self.cli_path().is_file();
        let needs_model = !self.has_model();
        if !needs_binary && !needs_model {
            return Ok(());
        }
        let binary_bytes = if needs_binary { self.binary.size } else { 0 };
        let model_bytes = if needs_model { self.model.size } else { 0 };
        let total = binary_bytes
            .checked_add(model_bytes)
            .ok_or_else(|| Error::Other("whisper download size overflow".into()))?;
        let data_dir = self.models.parent().unwrap_or_else(|| Path::new("."));
        let data_dir = if data_dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            data_dir
        };
        fs::create_dir_all(data_dir)?;
        let staging = tempfile::Builder::new()
            .prefix(".whisper-")
            .tempdir_in(data_dir)?;
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(15))
            .timeout_read(Duration::from_secs(30))
            .try_proxy_from_env(false)
            .user_agent(crate::USER_AGENT)
            .build();

        // Finish both downloads and extraction before making any files visible to transcribe().
        let mut done = 0;
        progress(done, total);
        if needs_binary {
            let archive = download(&agent, &self.binary, staging.path(), ARCHIVE, |bytes| {
                progress(bytes, total);
            })?;
            unpack_binary(&archive, &staging.path().join("bin"))?;
            fs::remove_file(archive)?;
            done = binary_bytes;
        }
        if needs_model {
            download(
                &agent,
                &self.model,
                staging.path(),
                self.choice.filename(),
                |bytes| {
                    progress(done + bytes, total);
                },
            )?;
        }

        // Publish a fresh installation in one rename. A second model can be added independently.
        if needs_binary && needs_model && !self.models.try_exists()? {
            match fs::rename(staging.path(), &self.models) {
                Ok(()) => return Ok(()),
                Err(error) if !self.models.try_exists()? => return Err(error.into()),
                Err(_) => (), // Another installer created the directory while we downloaded.
            }
        }
        fs::create_dir_all(&self.models)?;
        if needs_binary && !self.cli_path().is_file() {
            self.publish_binary(&staging.path().join("bin"))?;
        }
        if needs_model && !self.has_model() {
            fs::rename(
                staging.path().join(self.choice.filename()),
                self.model_path(),
            )?;
        }
        Ok(())
    }

    fn publish_binary(&self, staged_bin: &Path) -> Result<()> {
        let bin = self.models.join("bin");
        match fs::rename(staged_bin, &bin) {
            Ok(()) => return Ok(()),
            Err(_) if self.cli_path().is_file() => return Ok(()),
            Err(error) if !bin.is_dir() => return Err(error.into()),
            Err(_) => (),
        }
        // Repair an existing bin directory by making the executable visible last.
        for entry in fs::read_dir(staged_bin)? {
            let entry = entry?;
            if entry.file_name() != CLI {
                fs::rename(entry.path(), bin.join(entry.file_name()))?;
            }
        }
        fs::rename(staged_bin.join(CLI), self.cli_path())?;
        Ok(())
    }

    pub fn transcribe(&self, wav: &Path) -> Result<String> {
        if !self.is_installed() {
            return Err(Error::Other(
                "whisper binary and selected model must be installed".into(),
            ));
        }
        let mut command = Command::new(path::absolute(self.cli_path())?);
        command
            .arg("-m")
            .arg(self.model_path())
            .arg("-f")
            .arg(wav)
            .args(["-nt", "-l", "en"]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let output = command.output()?;
        if !output.status.success() {
            return Err(Error::Other(format!(
                "whisper-cli exited with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }
}

fn download(
    agent: &ureq::Agent,
    source: &DownloadSource,
    directory: &Path,
    filename: &str,
    mut progress: impl FnMut(u64),
) -> Result<PathBuf> {
    let response = agent
        .get(&source.url)
        .call()
        .map_err(|error| Error::Other(format!("download {filename}: {error}")))?;
    let mut reader = response.into_reader();
    let part = directory.join(format!("{filename}.part"));
    let mut output = BufWriter::new(File::create_new(&part)?);
    let mut hash = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut size = 0;
    loop {
        let count = reader
            .read(&mut buf)
            .map_err(|error| Error::Other(format!("download {filename} interrupted: {error}")))?;
        if count == 0 {
            break;
        }
        size += count as u64;
        if size > source.size {
            break;
        }
        let chunk = &buf[..count];
        output.write_all(chunk)?;
        hash.update(chunk);
        progress(size);
    }
    if size != source.size {
        return Err(Error::Other(format!(
            "download {filename}: expected {} bytes, received {size}",
            source.size
        )));
    }
    if !hex::encode(hash.finalize()).eq_ignore_ascii_case(&source.sha256) {
        return Err(Error::Other(format!(
            "download {filename}: SHA-256 checksum mismatch"
        )));
    }
    output.flush()?;
    drop(output);
    let verified = directory.join(filename);
    fs::rename(part, &verified)?;
    Ok(verified)
}

fn unpack_binary(path: &Path, bin: &Path) -> Result<()> {
    let zip_error = |error| Error::Other(format!("whisper binary archive: {error}"));
    let mut archive = zip::ZipArchive::new(File::open(path)?).map_err(zip_error)?;
    let cli_dir = (0..archive.len())
        .find_map(|index| {
            let entry = archive.by_index(index).ok()?;
            let name = entry.enclosed_name()?;
            (entry.is_file()
                && name
                    .file_name()
                    .is_some_and(|file| file.eq_ignore_ascii_case(CLI)))
            .then(|| name.parent().unwrap_or_else(|| Path::new("")).to_path_buf())
        })
        .ok_or_else(|| Error::Other(format!("whisper binary archive is missing {CLI}")))?;
    fs::create_dir(bin)?;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(zip_error)?;
        let Some(name) = entry
            .enclosed_name()
            .filter(|name| name.parent() == Some(&cli_dir))
        else {
            continue;
        };
        let Some(file) = name
            .file_name()
            .and_then(|file| file.to_str())
            .filter(|_| entry.is_file())
        else {
            continue;
        };
        let destination = if file.eq_ignore_ascii_case(CLI) {
            bin.join(CLI)
        } else if name
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"))
        {
            bin.join(file)
        } else {
            continue;
        };
        let mut output = File::create_new(destination)?;
        io::copy(&mut entry, &mut output)?;
    }
    Ok(())
}
