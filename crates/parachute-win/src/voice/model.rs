//! Speech models from the sherpa-onnx GitHub releases, fetched on first use. The archive is
//! checked against a pinned SHA-256 before any file is extracted.
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub struct Model {
    folder: &'static str,
    archive: &'static str,
    sha256: &'static str,
    size: u64,
    /// Files kept from the archive, with their sizes.
    files: &'static [(&'static str, u64)],
}

/// NVIDIA Parakeet TDT 0.6B v3 (CC-BY-4.0), int8 export by sherpa-onnx.
pub const PARAKEET: Model = Model {
    folder: "sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8",
    archive: "asr-models/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8.tar.bz2",
    sha256: "a2bc508667e1016024d4a335627c1f3d866a0b9e70a2279fed299b18e756e3d1",
    size: 488_251_891,
    files: &[
        ("tokens.txt", 93_939),
        ("joiner.int8.onnx", 6_355_277),
        ("decoder.int8.onnx", 11_845_274),
        ("encoder.int8.onnx", 653_312_901),
    ],
};

/// Supertone Supertonic 3 (OpenRAIL-M), int8 export by sherpa-onnx.
pub const SUPERTONIC: Model = Model {
    folder: "sherpa-onnx-supertonic-3-tts-int8-2026-05-11",
    archive: "tts-models/sherpa-onnx-supertonic-3-tts-int8-2026-05-11.tar.bz2",
    sha256: "82fa96f91c4ef8abaae3a14a3f4153facf88bed821d1f7331cec2700f432c427",
    size: 128_774_318,
    files: &[
        ("LICENSE", 1_070),
        ("tts.json", 8_253),
        ("unicode_indexer.bin", 262_144),
        ("voice.bin", 517_168),
        ("duration_predictor.int8.onnx", 3_700_147),
        ("vocoder.int8.onnx", 25_991_073),
        ("text_encoder.int8.onnx", 36_416_150),
        ("vector_estimator.int8.onnx", 78_400_833),
    ],
};

impl Model {
    pub fn dir(&self) -> PathBuf {
        dirs::data_local_dir().unwrap_or_else(|| PathBuf::from(".")).join("Parachute").join("models").join(self.folder)
    }

    pub fn path(&self, name: &str) -> String {
        self.dir().join(name).to_string_lossy().into_owned()
    }

    /// Files are renamed into place only after extraction from a verified archive.
    pub fn present(&self) -> bool {
        let dir = self.dir();
        self.files.iter().all(|(name, size)| std::fs::metadata(dir.join(name)).is_ok_and(|m| m.len() == *size))
    }

    /// Download, verify and unpack. `progress` receives whole percent of the download.
    pub fn fetch(&self, mut progress: impl FnMut(u32)) -> anyhow::Result<()> {
        let dir = self.dir();
        std::fs::create_dir_all(&dir)?;
        let archive = dir.join("download.tar.bz2.part");
        let url = format!("https://github.com/k2-fsa/sherpa-onnx/releases/download/{}", self.archive);
        let client = reqwest::blocking::Client::builder().timeout(None).build()?;
        let mut response = client.get(url).send()?.error_for_status()?;
        let mut out = std::io::BufWriter::new(std::fs::File::create(&archive)?);
        let mut hash = Sha256::new();
        let mut buf = vec![0u8; 1 << 16];
        let (mut done, mut shown) = (0u64, u32::MAX);
        loop {
            let n = response.read(&mut buf)?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
            hash.update(&buf[..n]);
            done += n as u64;
            let percent = (done * 100 / self.size).min(100) as u32;
            if percent != shown {
                shown = percent;
                progress(percent);
            }
        }
        out.flush()?;
        drop(out);
        let digest: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        let result = if digest == self.sha256 { unpack(&archive, &dir, self) } else { Err(anyhow::anyhow!("the download failed its checksum")) };
        let _ = std::fs::remove_file(&archive);
        result
    }
}

fn unpack(archive: &Path, dir: &Path, model: &Model) -> anyhow::Result<()> {
    let file = std::io::BufReader::new(std::fs::File::open(archive)?);
    let mut tar = tar::Archive::new(bzip2::read::BzDecoder::new(file));
    for entry in tar.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        if path.parent().and_then(|p| p.to_str()) != Some(model.folder) {
            continue;
        }
        let Some((name, _)) = model.files.iter().find(|(f, _)| *f == name) else { continue };
        let part = dir.join(format!("{name}.part"));
        std::io::copy(&mut entry, &mut std::fs::File::create(&part)?)?;
        std::fs::rename(&part, dir.join(name))?;
    }
    anyhow::ensure!(model.present(), "the archive is missing files");
    Ok(())
}
