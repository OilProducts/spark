//! NVIDIA Parakeet TDT 0.6B v3 (CC BY 4.0), INT8 export by sherpa-onnx.
//! Only explicit installation needs a network connection.
use std::fs::{self, File};
use std::io::{self, Read, Seek};
use std::path::Path;
use std::time::Duration;

use bzip2::read::BzDecoder;
use sha2::{Digest, Sha256};
use sherpa_onnx::{OfflineRecognizer, OfflineRecognizerConfig};

pub(super) const NAME: &str = "sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8";
const SHA256: &str = "a2bc508667e1016024d4a335627c1f3d866a0b9e70a2279fed299b18e756e3d1";
const ARCHIVE_BYTES: u64 = 488_251_891;
const FILES: [(&str, u64); 4] = [
    ("encoder.int8.onnx", 653_312_901),
    ("decoder.int8.onnx", 11_845_274),
    ("joiner.int8.onnx", 6_355_277),
    ("tokens.txt", 93_939),
];

pub(super) fn ready(dir: &Path) -> bool {
    FILES.iter().all(|(name, size)| {
        dir.join(name)
            .metadata()
            .is_ok_and(|m| m.is_file() && m.len() == *size)
    })
}

pub(super) fn install(dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    if ready(dir) {
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    let url = format!(
        "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/{NAME}.tar.bz2"
    );
    let response = reqwest::blocking::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(1800))
        .build()?
        .get(url)
        .send()?
        .error_for_status()?;
    let mut file = tempfile::tempfile_in(dir)?;
    if io::copy(&mut response.take(ARCHIVE_BYTES + 1), &mut file)? != ARCHIVE_BYTES {
        return Err("The dictation download has the wrong size.".into());
    }
    unpack(dir, file)?;
    Ok(())
}

pub(super) fn unpack(dir: &Path, mut file: File) -> io::Result<()> {
    file.rewind()?;
    let mut sha = Sha256::new();
    io::copy(&mut file, &mut sha)?;
    if format!("{:x}", sha.finalize()) != SHA256 {
        return Err(io::Error::other(
            "The dictation download failed verification.",
        ));
    }
    file.rewind()?;
    let mut archive = tar::Archive::new(BzDecoder::new(file));
    for entry in archive.entries()? {
        let mut entry = entry?;
        // Extract only model data, never paths or symlinks from the archive.
        for (name, size) in FILES {
            if entry.path()? == Path::new(NAME).join(name) {
                let mut temp = tempfile::NamedTempFile::new_in(dir)?;
                if io::copy(&mut entry, &mut temp)? != size {
                    return Err(io::Error::other("Incomplete dictation model."));
                }
                temp.persist(dir.join(name))?;
                break;
            }
        }
    }
    if !ready(dir) {
        return Err(io::Error::other("Missing dictation model files."));
    }
    Ok(())
}

pub(super) fn transcribe(dir: &Path, rate: u32, samples: &[f32]) -> Result<String, String> {
    let silent = "No speech detected. Try again.";
    if samples.len() < rate as usize / 5 || samples.iter().all(|&v| v == 0.) {
        return Err(silent.into());
    }
    if !ready(dir) {
        return Err("Download the dictation model first.".into());
    }
    let path = |n: usize| Some(dir.join(FILES[n].0).to_string_lossy().into_owned());
    let mut config = OfflineRecognizerConfig::default();
    let model = &mut config.model_config;
    model.transducer.encoder = path(0);
    model.transducer.decoder = path(1);
    model.transducer.joiner = path(2);
    model.tokens = path(3);
    model.num_threads = 4;
    model.provider = Some("cpu".into());
    model.model_type = Some("nemo_transducer".into());
    // Load on demand so the model and its working memory leave RAM after each clip.
    let recognizer =
        OfflineRecognizer::create(&config).ok_or("Cannot load the dictation model.")?;
    let stream = recognizer.create_stream();
    stream.accept_waveform(rate as i32, samples);
    recognizer.decode(&stream);
    let result = stream
        .get_result()
        .ok_or("Cannot transcribe this recording.")?;
    let text = result.text.trim();
    if text.is_empty() {
        return Err(silent.into());
    }
    Ok(text.to_owned())
}
