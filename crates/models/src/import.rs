//! Importing a model file chosen in File Explorer.
//!
//! * `inspect` reads only the GGUF header and the drive type, and recommends
//!   linking the file in place (fast internal SSD) or copying it into the
//!   library (spinning disk, USB or SD card).
//! * Copying is pipelined: a reader thread fills 16 MiB buffers while the
//!   writer thread writes and hashes the previous one, so a slow source disk
//!   and the destination SSD work at the same time. Buffers are recycled, so
//!   memory stays at ~64 MiB no matter how large the model is. The copy goes to
//!   a `.part` file and is renamed only after it is complete and flushed.
use crate::gguf::{self, GgufInfo};
use crate::library::{self, LocalModel, Storage, DEFAULT_CONTEXT};
use crate::system::{self, MediaKind, Volume};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const CHUNK: usize = 16 * 1024 * 1024;
const BUFFERS: usize = 4;
/// Space left free on the destination drive after a copy.
const FREE_MARGIN: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Link,
    Copy,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RamFit {
    /// Fits in currently free RAM.
    Fits,
    /// Fits in total RAM, but other programs will be paged out.
    Tight,
    /// Larger than this PC's RAM; it would run from disk at a crawl.
    TooLarge,
}

#[derive(Debug, Clone, Serialize)]
pub struct Preview {
    pub path: PathBuf,
    pub parts: Vec<PathBuf>,
    pub size_bytes: u64,
    pub info: GgufInfo,
    pub suggested_name: String,
    pub source: Volume,
    pub library: Volume,
    pub recommended: Mode,
    pub reason: String,
    pub copy_possible: bool,
    pub ram_estimate_bytes: u64,
    pub ram_total_bytes: u64,
    pub ram_available_bytes: u64,
    pub ram_fit: RamFit,
    pub already_imported: Option<String>,
}

pub fn inspect(path: &Path) -> Result<Preview, String> {
    let path = crate::plain_path(
        std::fs::canonicalize(path).map_err(|e| format!("Could not open {}: {e}", path.display()))?,
    );
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("gguf")) {
        return Err("Choose a .gguf model file.".into());
    }
    let info = gguf::read(&path)?;
    let parts = gguf::parts(&path, info.split_count)?;
    let size_bytes = parts
        .iter()
        .map(|p| std::fs::metadata(p).map(|m| m.len()))
        .sum::<Result<u64, _>>()
        .map_err(|e| format!("Could not read the model size: {e}"))?;
    let source = system::volume(&path)?;
    let lib = library::get();
    let library = system::volume(&lib.files_dir())?;
    let same_drive = source.root.eq_ignore_ascii_case(&library.root);
    let copy_possible = !same_drive && library.free_bytes > size_bytes + FREE_MARGIN;
    let (recommended, reason) = if same_drive {
        (Mode::Link, "The file is already on the library drive; it is used in place with no copy.".to_string())
    } else if source.removable && copy_possible {
        (Mode::Copy, "This is a removable drive (USB/SD). Copy it so agents keep working when it is unplugged, and load from the faster internal disk.".into())
    } else if source.media == MediaKind::Hdd && library.media == MediaKind::Ssd && copy_possible {
        (Mode::Copy, "This is a spinning hard disk. Copy it to the SSD once and every later load is several times faster.".into())
    } else if !copy_possible && (source.removable || source.media == MediaKind::Hdd) {
        (Mode::Link, format!("Copying would be faster to load, but {} has too little free space. It will be used in place.", library.root))
    } else {
        (Mode::Link, "This drive is fast enough. The file is used in place, memory-mapped with no copy.".into())
    };
    let n_ctx = info.context_length.map_or(DEFAULT_CONTEXT as u64, |c| c.min(DEFAULT_CONTEXT as u64));
    let ram_estimate_bytes = size_bytes + info.kv_cache_bytes(n_ctx) + library::COMPUTE_OVERHEAD;
    let mem = system::memory();
    let ram_fit = if mem.total_bytes == 0 || ram_estimate_bytes <= mem.available_bytes {
        RamFit::Fits
    } else if ram_estimate_bytes < mem.total_bytes * 9 / 10 {
        RamFit::Tight
    } else {
        RamFit::TooLarge
    };
    let suggested_name = info.name.clone().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| {
        path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
    });
    Ok(Preview {
        already_imported: lib.find_by_source(&path).map(|m| m.name),
        path,
        parts,
        size_bytes,
        info,
        suggested_name: suggested_name.chars().take(80).collect(),
        source,
        library,
        recommended,
        reason,
        copy_possible,
        ram_estimate_bytes,
        ram_total_bytes: mem.total_bytes,
        ram_available_bytes: mem.available_bytes,
        ram_fit,
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct Progress {
    pub copied_bytes: u64,
    pub total_bytes: u64,
    pub bytes_per_second: u64,
}

/// Imports the model. `on_progress` is called at most ~10 times a second.
/// Setting `cancel` stops a copy and removes the partial file.
pub fn import(
    path: &Path,
    mode: Mode,
    name: &str,
    cancel: Arc<AtomicBool>,
    mut on_progress: impl FnMut(Progress),
) -> Result<LocalModel, String> {
    let preview = inspect(path)?;
    let name = name.trim();
    if name.is_empty() || name.len() > 80 {
        return Err("Give the model a name of 1–80 characters.".into());
    }
    if mode == Mode::Copy && !preview.copy_possible {
        return Err(format!(
            "Not enough free space on {} to copy {:.1} GB (keeping 2 GB free).",
            preview.library.root,
            preview.size_bytes as f64 / 1e9
        ));
    }
    let lib = library::get();
    let id = uuid::Uuid::new_v4().to_string();
    let (paths, storage, blake3) = match mode {
        Mode::Link => (preview.parts.clone(), Storage::Linked, None),
        Mode::Copy => {
            let folder = lib.files_dir().join(&id);
            std::fs::create_dir_all(&folder).map_err(|e| format!("Could not create {}: {e}", folder.display()))?;
            match copy_parts(&preview.parts, &folder, preview.size_bytes, &cancel, &mut on_progress) {
                Ok((paths, hash)) => (paths, Storage::Copied, Some(hash)),
                Err(e) => {
                    let _ = std::fs::remove_dir_all(&folder);
                    return Err(e);
                }
            }
        }
    };
    let context_size = preview
        .info
        .context_length
        .map_or(DEFAULT_CONTEXT, |c| c.min(DEFAULT_CONTEXT as u64) as u32)
        .max(512);
    let model = LocalModel {
        id,
        name: name.to_owned(),
        path: paths[0].clone(),
        parts: paths,
        size_bytes: preview.size_bytes,
        storage,
        source: preview.path,
        source_volume: preview.source,
        info: preview.info,
        keep_in_ram: false,
        context_size,
        blake3,
        imported_at: SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()),
    };
    lib.add(model.clone())?;
    Ok(model)
}

fn copy_parts(
    parts: &[PathBuf],
    folder: &Path,
    total: u64,
    cancel: &AtomicBool,
    on_progress: &mut impl FnMut(Progress),
) -> Result<(Vec<PathBuf>, String), String> {
    let started = Instant::now();
    let mut last_report = Instant::now();
    let mut copied = 0u64;
    let mut hasher = blake3::Hasher::new();
    let mut out_paths = Vec::with_capacity(parts.len());
    for part in parts {
        let file_name = part.file_name().ok_or("Invalid model file name.")?;
        let dest = folder.join(file_name);
        let tmp = dest.with_extension("gguf.part");
        let reader = File::open(part).map_err(|e| format!("Could not open {}: {e}", part.display()))?;
        let mut writer = File::create(&tmp).map_err(|e| format!("Could not create {}: {e}", tmp.display()))?;
        // Reserve the full size up front: one contiguous allocation, less fragmentation.
        if let Ok(meta) = reader.metadata() {
            let _ = writer.set_len(meta.len());
        }
        pipelined(reader, &mut writer, &mut hasher, cancel, |n| {
            copied += n as u64;
            if last_report.elapsed().as_millis() >= 100 {
                last_report = Instant::now();
                let secs = started.elapsed().as_secs_f64().max(0.001);
                on_progress(Progress { copied_bytes: copied, total_bytes: total, bytes_per_second: (copied as f64 / secs) as u64 });
            }
        })?;
        writer.sync_all().map_err(|e| format!("Could not finish writing the copy: {e}"))?;
        drop(writer);
        std::fs::rename(&tmp, &dest).map_err(|e| format!("Could not finish the copy: {e}"))?;
        out_paths.push(dest);
    }
    let secs = started.elapsed().as_secs_f64().max(0.001);
    on_progress(Progress { copied_bytes: copied, total_bytes: total, bytes_per_second: (copied as f64 / secs) as u64 });
    Ok((out_paths, hasher.finalize().to_hex().to_string()))
}

/// Reader thread → bounded channel → this thread writes and hashes.
fn pipelined(
    mut reader: File,
    writer: &mut File,
    hasher: &mut blake3::Hasher,
    cancel: &AtomicBool,
    mut on_bytes: impl FnMut(usize),
) -> Result<(), String> {
    let (full_tx, full_rx) = mpsc::sync_channel::<Result<(Vec<u8>, usize), String>>(BUFFERS);
    let (empty_tx, empty_rx) = mpsc::sync_channel::<Vec<u8>>(BUFFERS);
    for _ in 0..BUFFERS {
        empty_tx.send(vec![0u8; CHUNK]).expect("buffer pool");
    }
    let stop = Arc::new(AtomicBool::new(false));
    let stop_reader = stop.clone();
    let reader_thread = std::thread::spawn(move || {
        while let Ok(mut buf) = empty_rx.recv() {
            if stop_reader.load(Ordering::Relaxed) {
                return;
            }
            // Fill the whole buffer (read may return short counts).
            let mut filled = 0;
            while filled < buf.len() {
                match reader.read(&mut buf[filled..]) {
                    Ok(0) => break,
                    Ok(n) => filled += n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(e) => {
                        let _ = full_tx.send(Err(format!("Read failed (was the drive unplugged?): {e}")));
                        return;
                    }
                }
            }
            if filled == 0 || full_tx.send(Ok((buf, filled))).is_err() {
                return;
            }
        }
    });
    let result = (|| {
        for item in full_rx.iter() {
            if cancel.load(Ordering::Relaxed) {
                return Err("Import cancelled.".to_string());
            }
            let (buf, n) = item?;
            writer.write_all(&buf[..n]).map_err(|e| format!("Write failed (is the disk full?): {e}"))?;
            // Multi-threaded hashing of each 16 MiB chunk keeps up with NVMe speeds.
            hasher.update_rayon(&buf[..n]);
            on_bytes(n);
            if empty_tx.send(buf).is_err() {
                break;
            }
        }
        Ok(())
    })();
    stop.store(true, Ordering::Relaxed);
    drop(empty_tx);
    drop(full_rx);
    let _ = reader_thread.join();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_and_copy_import_round_trip() {
        let data = std::env::temp_dir().join(format!("models-{}", uuid::Uuid::new_v4()));
        let src_dir = data.join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        let lib = library::open(&data).unwrap();
        let src = src_dir.join("fixture.gguf");
        crate::gguf::tests::fixture(&src);
        let preview = inspect(&src).unwrap();
        assert_eq!(preview.info.architecture, "llama");
        assert_eq!(preview.recommended, Mode::Link, "same drive is always linked");

        let linked = import(&src, Mode::Link, "Linked", Arc::default(), |_| {}).unwrap();
        assert_eq!(linked.storage, Storage::Linked);
        assert_eq!(linked.path, crate::plain_path(std::fs::canonicalize(&src).unwrap()));

        // Copy is exercised directly: `import` refuses it on the same drive.
        let folder = lib.files_dir().join("copy-test");
        std::fs::create_dir_all(&folder).unwrap();
        let mut calls = 0;
        let (paths, hash) = copy_parts(&[src.clone()], &folder, preview.size_bytes, &AtomicBool::new(false), &mut |_| calls += 1).unwrap();
        assert_eq!(std::fs::read(&paths[0]).unwrap(), std::fs::read(&src).unwrap());
        assert_eq!(hash, blake3::hash(&std::fs::read(&src).unwrap()).to_hex().to_string());
        assert!(calls >= 1);
        assert!(copy_parts(&[src.clone()], &folder, 1, &AtomicBool::new(true), &mut |_| {}).unwrap_err().contains("cancelled"));

        lib.remove(&linked.id).unwrap();
        assert!(src.is_file(), "removing a linked model never deletes the user's file");
        std::fs::remove_dir_all(data).unwrap();
    }
}
