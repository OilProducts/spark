use super::{Path, capture, model};
use std::fs::File;

#[test]
fn stereo_input_is_downmixed_and_bounded() {
    let mut audio = capture::Audio::default();
    audio.rate = 1;
    audio.append(&[i16::MIN, 0, 16384, 16384], 2);
    assert_eq!(audio.samples, [-0.5, 0.5]);
    audio.append(&[0f32; 100], 1);
    assert_eq!(audio.samples.len(), capture::MAX_SECONDS as usize);
}

#[test]
fn an_unverified_model_is_never_extracted() {
    let dir = tempfile::tempdir().unwrap();
    let file = tempfile::tempfile().unwrap();
    assert!(model::unpack(dir.path(), file).is_err());
    assert!(!model::ready(dir.path()));
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}

#[test]
fn silence_keeps_the_draft_empty_without_loading_a_model() {
    let err = model::transcribe(Path::new("."), 16000, &[0.; 16000]).unwrap_err();
    assert!(err.contains("No speech"));
}

#[test]
#[ignore = "Set SPARK_TEST_PARAKEET_ARCHIVE to the upstream model archive for an offline recognition check"]
fn transcribes_the_packaged_english_sample_offline() {
    let path = std::env::var("SPARK_TEST_PARAKEET_ARCHIVE").unwrap();
    let dir = tempfile::tempdir().unwrap();
    model::unpack(dir.path(), File::open(&path).unwrap()).unwrap();
    assert!(model::ready(dir.path()));
    let mut archive = tar::Archive::new(bzip2::read::BzDecoder::new(File::open(path).unwrap()));
    let mut entry = archive
        .entries()
        .unwrap()
        .map(Result::unwrap)
        .find(|e| e.path().unwrap().ends_with("test_wavs/en.wav"))
        .unwrap();
    let wave = dir.path().join("en.wav");
    entry.unpack(&wave).unwrap();
    let wav = sherpa_onnx::Wave::read(wave.to_str().unwrap()).unwrap();
    let text = model::transcribe(dir.path(), wav.sample_rate() as u32, wav.samples()).unwrap();
    assert!(
        text.to_lowercase()
            .contains("what you can do for your country"),
        "{text}"
    );
}
