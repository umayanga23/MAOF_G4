//! Reads only the GGUF header and metadata (a few KiB to a few MiB), never the
//! weights, so checking a 40 GB file on a USB disk takes milliseconds.
//! Large arrays such as the tokenizer vocabulary are skipped by seeking.
use serde::Serialize;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 4] = b"GGUF";
/// Header metadata above this is not a real model; stops a corrupt length from
/// making us read or allocate gigabytes.
const MAX_STRING: u64 = 16 * 1024 * 1024;
const MAX_KV: u64 = 1 << 20;

#[derive(Debug, Clone, Serialize, serde::Deserialize, PartialEq)]
pub struct GgufInfo {
    pub version: u32,
    pub architecture: String,
    pub name: Option<String>,
    pub quantization: String,
    pub tensor_count: u64,
    pub context_length: Option<u64>,
    pub block_count: Option<u64>,
    pub embedding_length: Option<u64>,
    pub head_count: Option<u64>,
    pub head_count_kv: Option<u64>,
    pub has_chat_template: bool,
    /// 1 for a single file; N for `name-00001-of-0000N.gguf` split models.
    pub split_count: u32,
}

impl GgufInfo {
    /// f16 KV-cache bytes for `n_ctx` tokens; the per-agent memory on top of the
    /// (shared, memory-mapped) weights.
    pub fn kv_cache_bytes(&self, n_ctx: u64) -> u64 {
        let layers = self.block_count.unwrap_or(32);
        let embd = self.embedding_length.unwrap_or(4096);
        let heads = self.head_count.unwrap_or(32).max(1);
        let kv_heads = self.head_count_kv.unwrap_or(heads).max(1);
        let head_dim = embd / heads;
        // K and V, 2 bytes per f16 value.
        2 * layers * n_ctx * kv_heads * head_dim * 2
    }
}

#[derive(Debug)]
enum Value {
    U64(u64),
    Str(String),
    Other,
}

struct Reader<R> {
    r: R,
}
impl<R: Read + Seek> Reader<R> {
    fn u8(&mut self) -> Result<u8, String> {
        let mut b = [0; 1];
        self.r.read_exact(&mut b).map_err(eof)?;
        Ok(b[0])
    }
    fn u32(&mut self) -> Result<u32, String> {
        let mut b = [0; 4];
        self.r.read_exact(&mut b).map_err(eof)?;
        Ok(u32::from_le_bytes(b))
    }
    fn u64(&mut self) -> Result<u64, String> {
        let mut b = [0; 8];
        self.r.read_exact(&mut b).map_err(eof)?;
        Ok(u64::from_le_bytes(b))
    }
    fn skip(&mut self, n: u64) -> Result<(), String> {
        let n = i64::try_from(n).map_err(|_| "GGUF metadata is corrupt.".to_string())?;
        self.r.seek(SeekFrom::Current(n)).map_err(eof)?;
        Ok(())
    }
    fn string(&mut self) -> Result<String, String> {
        let len = self.u64()?;
        if len > MAX_STRING {
            return Err("GGUF metadata is corrupt (oversized string).".into());
        }
        let mut b = vec![0; len as usize];
        self.r.read_exact(&mut b).map_err(eof)?;
        Ok(String::from_utf8_lossy(&b).into_owned())
    }
    fn skip_string(&mut self) -> Result<(), String> {
        let len = self.u64()?;
        if len > MAX_STRING {
            return Err("GGUF metadata is corrupt (oversized string).".into());
        }
        self.skip(len)
    }
    /// Reads small scalars and strings; arrays are skipped without allocating.
    fn value(&mut self, kind: u32, keep_strings: bool) -> Result<Value, String> {
        Ok(match kind {
            0 | 1 | 7 => Value::U64(self.u8()? as u64),
            2 | 3 => {
                let mut b = [0; 2];
                self.r.read_exact(&mut b).map_err(eof)?;
                Value::U64(u16::from_le_bytes(b) as u64)
            }
            4 | 5 => Value::U64(self.u32()? as u64),
            6 => {
                self.u32()?;
                Value::Other
            }
            10 | 11 => Value::U64(self.u64()?),
            12 => {
                self.u64()?;
                Value::Other
            }
            8 if keep_strings => Value::Str(self.string()?),
            8 => {
                self.skip_string()?;
                Value::Other
            }
            9 => {
                let elem = self.u32()?;
                let n = self.u64()?;
                let fixed = match elem {
                    0 | 1 | 7 => Some(1),
                    2 | 3 => Some(2),
                    4 | 5 | 6 => Some(4),
                    10 | 11 | 12 => Some(8),
                    _ => None,
                };
                match (elem, fixed) {
                    (_, Some(size)) => self.skip(n.checked_mul(size).ok_or("GGUF array is corrupt.")?)?,
                    (8, None) => {
                        for _ in 0..n {
                            self.skip_string()?;
                        }
                    }
                    _ => return Err("GGUF metadata uses an unsupported nested array.".into()),
                }
                Value::Other
            }
            _ => return Err(format!("GGUF metadata has an unknown value type {kind}.")),
        })
    }
}
fn eof(e: std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::UnexpectedEof {
        "The file ends inside its GGUF header; it is truncated or not a model.".into()
    } else {
        format!("Could not read the model file: {e}")
    }
}

pub fn read(path: &Path) -> Result<GgufInfo, String> {
    let file = File::open(path).map_err(|e| format!("Could not open {}: {e}", path.display()))?;
    // 256 KiB buffer: the header is read in a handful of syscalls even on a slow HDD.
    let mut r = Reader { r: BufReader::with_capacity(256 * 1024, file) };
    let mut magic = [0; 4];
    r.r.read_exact(&mut magic).map_err(eof)?;
    if &magic != MAGIC {
        return Err("This is not a GGUF model file. Choose a .gguf file (llama.cpp format).".into());
    }
    let version = r.u32()?;
    if !(2..=3).contains(&version) {
        return Err(format!("GGUF version {version} is not supported (need 2 or 3)."));
    }
    let tensor_count = r.u64()?;
    let kv_count = r.u64()?;
    if kv_count > MAX_KV {
        return Err("GGUF metadata is corrupt (too many keys).".into());
    }
    let mut info = GgufInfo {
        version,
        architecture: String::new(),
        name: None,
        quantization: "unknown".into(),
        tensor_count,
        context_length: None,
        block_count: None,
        embedding_length: None,
        head_count: None,
        head_count_kv: None,
        has_chat_template: false,
        split_count: 1,
    };
    let mut arch_values: Vec<(String, u64)> = Vec::new();
    for _ in 0..kv_count {
        let key = r.string()?;
        let kind = r.u32()?;
        let keep = matches!(key.as_str(), "general.architecture" | "general.name");
        match (key.as_str(), r.value(kind, keep)?) {
            ("general.architecture", Value::Str(s)) => info.architecture = s,
            ("general.name", Value::Str(s)) => info.name = Some(s),
            ("general.file_type", Value::U64(t)) => info.quantization = file_type(t).into(),
            ("tokenizer.chat_template", _) => info.has_chat_template = true,
            ("split.count", Value::U64(n)) => info.split_count = n.clamp(1, 999) as u32,
            (k, Value::U64(v)) => arch_values.push((k.to_owned(), v)),
            _ => {}
        }
    }
    if info.architecture.is_empty() {
        return Err("The GGUF file has no model architecture; it may be a LoRA or vocab file.".into());
    }
    let arch = info.architecture.clone();
    let get = |suffix: &str| {
        let key = format!("{arch}.{suffix}");
        arch_values.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
    };
    info.context_length = get("context_length");
    info.block_count = get("block_count");
    info.embedding_length = get("embedding_length");
    info.head_count = get("attention.head_count");
    info.head_count_kv = get("attention.head_count_kv");
    Ok(info)
}

/// All files of a model: itself, or every `-0000k-of-0000N.gguf` part next to it.
pub fn parts(first: &Path, split_count: u32) -> Result<Vec<PathBuf>, String> {
    if split_count <= 1 {
        return Ok(vec![first.to_path_buf()]);
    }
    let name = first.file_name().and_then(|n| n.to_str()).ok_or("Invalid file name.")?;
    let marker = format!("-of-{split_count:05}.gguf");
    let stem = name
        .strip_suffix(&marker)
        .and_then(|s| s.get(..s.len().checked_sub(6)?))
        .ok_or("For a split model, choose the first part (…-00001-of-0000N.gguf).")?;
    if !name.contains("-00001-of-") {
        return Err("For a split model, choose the first part (…-00001-of-0000N.gguf).".into());
    }
    let dir = first.parent().unwrap_or(Path::new("."));
    (1..=split_count)
        .map(|k| {
            let p = dir.join(format!("{stem}-{k:05}{marker}"));
            if p.is_file() {
                Ok(p)
            } else {
                Err(format!("Missing model part: {}", p.display()))
            }
        })
        .collect()
}

fn file_type(t: u64) -> &'static str {
    match t {
        0 => "F32",
        1 => "F16",
        2 => "Q4_0",
        3 => "Q4_1",
        7 => "Q8_0",
        8 => "Q5_0",
        9 => "Q5_1",
        10 => "Q2_K",
        11 => "Q3_K_S",
        12 => "Q3_K_M",
        13 => "Q3_K_L",
        14 => "Q4_K_S",
        15 => "Q4_K_M",
        16 => "Q5_K_S",
        17 => "Q5_K_M",
        18 => "Q6_K",
        19 => "IQ2_XXS",
        20 => "IQ2_XS",
        21 => "Q2_K_S",
        22 => "IQ3_XS",
        23 => "IQ3_XXS",
        24 => "IQ1_S",
        25 => "IQ4_NL",
        26 => "IQ3_S",
        27 => "IQ3_M",
        28 => "IQ2_S",
        29 => "IQ2_M",
        30 => "IQ4_XS",
        31 => "IQ1_M",
        32 => "BF16",
        _ => "other",
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    fn s(out: &mut Vec<u8>, v: &str) {
        out.extend((v.len() as u64).to_le_bytes());
        out.extend(v.as_bytes());
    }
    /// A tiny but structurally valid GGUF header, including a large skipped array.
    pub(crate) fn fixture(path: &Path) {
        let mut b = b"GGUF".to_vec();
        b.extend(3u32.to_le_bytes());
        b.extend(0u64.to_le_bytes());
        b.extend(7u64.to_le_bytes());
        s(&mut b, "general.architecture");
        b.extend(8u32.to_le_bytes());
        s(&mut b, "llama");
        s(&mut b, "general.name");
        b.extend(8u32.to_le_bytes());
        s(&mut b, "Fixture 1B");
        s(&mut b, "general.file_type");
        b.extend(4u32.to_le_bytes());
        b.extend(15u32.to_le_bytes());
        s(&mut b, "llama.context_length");
        b.extend(4u32.to_le_bytes());
        b.extend(8192u32.to_le_bytes());
        s(&mut b, "llama.block_count");
        b.extend(4u32.to_le_bytes());
        b.extend(16u32.to_le_bytes());
        s(&mut b, "tokenizer.ggml.tokens");
        b.extend(9u32.to_le_bytes());
        b.extend(8u32.to_le_bytes());
        b.extend(3000u64.to_le_bytes());
        for i in 0..3000 {
            s(&mut b, &format!("tok{i}"));
        }
        s(&mut b, "tokenizer.chat_template");
        b.extend(8u32.to_le_bytes());
        s(&mut b, "{{ messages }}");
        b.extend(vec![0u8; 4096]); // stand-in for weights
        File::create(path).unwrap().write_all(&b).unwrap();
    }

    #[test]
    fn reads_metadata_and_skips_vocab() {
        let dir = std::env::temp_dir().join(format!("gguf-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("m.gguf");
        fixture(&p);
        let info = read(&p).unwrap();
        assert_eq!(info.architecture, "llama");
        assert_eq!(info.name.as_deref(), Some("Fixture 1B"));
        assert_eq!(info.quantization, "Q4_K_M");
        assert_eq!(info.context_length, Some(8192));
        assert_eq!(info.block_count, Some(16));
        assert!(info.has_chat_template);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_non_gguf_and_truncated_files() {
        let dir = std::env::temp_dir().join(format!("gguf-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("x.gguf");
        std::fs::write(&p, b"PK\x03\x04 not a model").unwrap();
        assert!(read(&p).unwrap_err().contains("not a GGUF"));
        fixture(&p);
        let bytes = std::fs::read(&p).unwrap();
        std::fs::write(&p, &bytes[..200]).unwrap();
        assert!(read(&p).unwrap_err().contains("truncated"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn finds_all_split_parts() {
        let dir = std::env::temp_dir().join(format!("gguf-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        for k in 1..=3 {
            std::fs::write(dir.join(format!("big-{k:05}-of-00003.gguf")), b"x").unwrap();
        }
        let found = parts(&dir.join("big-00001-of-00003.gguf"), 3).unwrap();
        assert_eq!(found.len(), 3);
        std::fs::remove_file(dir.join("big-00003-of-00003.gguf")).unwrap();
        assert!(parts(&dir.join("big-00001-of-00003.gguf"), 3).unwrap_err().contains("Missing"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
