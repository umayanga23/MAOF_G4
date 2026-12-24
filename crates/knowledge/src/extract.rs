//! Text of the files people keep: PDF, Word, web pages and plain text.
use quick_xml::events::Event;
use std::io::Read;
use std::path::Path;
use std::time::Duration;

pub const KINDS: &[&str] = &["pdf", "docx", "txt", "md", "markdown", "csv", "log", "html", "htm"];
/// Larger files are skipped and shown as such.
pub const MAX_BYTES: u64 = 40 * 1024 * 1024;
/// Text kept per file (a very long book).
const MAX_CHARS: usize = 3_000_000;
/// A damaged PDF can keep a reader busy for ever.
const PDF_TIME: Duration = Duration::from_secs(90);

pub fn supported(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| KINDS.contains(&e.to_lowercase().as_str()))
}

/// The file's text, or a plain reason why there is none.
pub fn file(path: &Path) -> Result<String, String> {
    let kind = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    if !KINDS.contains(&kind.as_str()) {
        return Err("This kind of file cannot be read. Use PDF, Word (.docx), text, Markdown or web page files.".into());
    }
    let f = std::fs::File::open(path).map_err(|e| format!("Could not open it: {e}"))?;
    let mut bytes = Vec::new();
    f.take(MAX_BYTES + 1).read_to_end(&mut bytes).map_err(|e| format!("Could not read it: {e}"))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(format!("Too large (more than {} MB).", MAX_BYTES / 1024 / 1024));
    }
    let text = match kind.as_str() {
        "pdf" => pdf(bytes)?,
        "docx" => docx(&bytes)?,
        "html" | "htm" => html(&plain(&bytes)).text,
        _ => plain(&bytes),
    };
    if text.trim().is_empty() {
        return Err(if kind == "pdf" { "No text inside. It may be a scan, which is only pictures.".into() } else { "It is empty.".into() });
    }
    Ok(text.chars().take(MAX_CHARS).collect())
}

/// Text in UTF-8 or UTF-16 (Notepad can save both).
pub fn plain(b: &[u8]) -> String {
    let wide = |from: fn([u8; 2]) -> u16| String::from_utf16_lossy(&b[2..].chunks_exact(2).map(|c| from([c[0], c[1]])).collect::<Vec<_>>());
    match b {
        [0xFF, 0xFE, ..] => wide(u16::from_le_bytes),
        [0xFE, 0xFF, ..] => wide(u16::from_be_bytes),
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => String::from_utf8_lossy(b).into_owned(),
    }
}

/// PDF text. The reader runs on its own thread: a damaged file may crash it,
/// nest deeply or never finish, and must not take the app with it.
pub fn pdf(bytes: Vec<u8>) -> Result<String, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("pdf-reader".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(move || {
            let out = std::panic::catch_unwind(|| pdf_extract::extract_text_from_mem(&bytes));
            let _ = tx.send(match out {
                Ok(Ok(text)) => Ok(text),
                Ok(Err(e)) if e.to_string().to_lowercase().contains("crypt") => Err("It is protected with a password.".to_owned()),
                Ok(Err(_)) | Err(_) => Err("This PDF could not be read. It may be damaged.".to_owned()),
            });
        })
        .map_err(|e| e.to_string())?;
    rx.recv_timeout(PDF_TIME).unwrap_or_else(|_| Err("Reading this PDF took too long, so it was skipped.".into()))
}

fn docx(bytes: &[u8]) -> Result<String, String> {
    let xml = zip_entry(bytes, "word/document.xml").ok_or("This is not a Word (.docx) file, or it is damaged or protected.")?;
    let mut reader = quick_xml::Reader::from_reader(xml.as_slice());
    let (mut out, mut in_text) = (String::new(), false);
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => match e.name().as_ref() {
                "w:t" => in_text = true,
                "w:tab" => out.push('\t'),
                _ => {}
            },
            Ok(Event::Empty(e)) => match e.name().as_ref() {
                "w:tab" => out.push('\t'),
                "w:br" | "w:cr" => out.push('\n'),
                _ => {}
            },
            Ok(Event::End(e)) => match e.name().as_ref() {
                "w:t" => in_text = false,
                "w:p" => out.push_str("\n\n"),
                "w:tc" => out.push('\t'),
                _ => {}
            },
            Ok(Event::Text(t)) if in_text => out.push_str(&t),
            Ok(Event::GeneralRef(r)) if in_text => match r.resolve_char_ref() {
                Ok(Some(c)) => out.push(c),
                _ => out.push_str(match &*r { "amp" => "&", "lt" => "<", "gt" => ">", "quot" => "\"", "apos" => "'", _ => "" }),
            },
            Ok(Event::Eof) => return Ok(out),
            Err(_) => return Err("This Word file is damaged.".into()),
            _ => {}
        }
    }
}

/// One file out of a ZIP archive (a .docx is one), found through its directory.
fn zip_entry(b: &[u8], wanted: &str) -> Option<Vec<u8>> {
    let u16_at = |i: usize| Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?) as usize);
    let u32_at = |i: usize| Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?) as usize);
    let from = b.len().saturating_sub(66_000);
    let end = b[from..].windows(4).rposition(|w| w == b"PK\x05\x06")? + from;
    let (count, mut at) = (u16_at(end + 10)?, u32_at(end + 16)?);
    for _ in 0..count {
        if b.get(at..at + 4)? != b"PK\x01\x02" {
            return None;
        }
        let (method, size) = (u16_at(at + 10)?, u32_at(at + 20)?);
        let (name, extra, note) = (u16_at(at + 28)?, u16_at(at + 30)?, u16_at(at + 32)?);
        if b.get(at + 46..at + 46 + name)? == wanted.as_bytes() {
            let local = u32_at(at + 42)?;
            let data = local + 30 + u16_at(local + 26)? + u16_at(local + 28)?;
            let raw = b.get(data..data.checked_add(size)?)?;
            return match method {
                0 => Some(raw.to_vec()),
                8 => {
                    let mut out = Vec::new();
                    // A tiny file can claim to unpack to gigabytes.
                    flate2::read::DeflateDecoder::new(raw).take(MAX_BYTES * 4).read_to_end(&mut out).ok()?;
                    Some(out)
                }
                _ => None,
            };
        }
        at += 46 + name + extra + note;
    }
    None
}

#[derive(Debug, Default, Clone)]
pub struct Page {
    pub title: String,
    pub text: String,
    /// The date the page gives for itself, if any (YYYY-MM-DD).
    pub date: String,
}

/// The readable part of a web page, without menus and scripts.
pub fn html(source: &str) -> Page {
    let doc = dom_query::Document::from(source);
    let one = |css: &str, attr: &str| doc.select(css).iter().find_map(|n| n.attr(attr).map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()));
    let date = one("meta[property='article:modified_time'],meta[property='article:published_time'],meta[name='date'],meta[itemprop='datePublished']", "content")
        .or_else(|| one("article time[datetime],main time[datetime]", "datetime"))
        .map(|d| d.chars().take(10).collect::<String>())
        .filter(|d| d.len() == 10 && d.chars().all(|c| c.is_ascii_digit() || c == '-'))
        .unwrap_or_default();
    let title = one("meta[property='og:title']", "content").unwrap_or_else(|| doc.select("title").text().trim().to_owned());
    doc.select("script,style,noscript,template,svg,iframe,nav,header,footer,aside,form,button,[hidden],[aria-hidden='true']").remove();
    let text = ["article", "main", "[role='main']"]
        .iter()
        .map(|css| doc.select(css).iter().map(|n| n.formatted_text().to_string()).collect::<Vec<_>>().join("\n\n"))
        .find(|t| t.trim().chars().count() > 400)
        .unwrap_or_else(|| doc.select("body").formatted_text().to_string());
    Page { title: title.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect(), text, date }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_lose_their_menus_and_keep_their_text_and_date() {
        let p = html("<html><head><title> My  page </title><meta property='article:published_time' content='2026-03-04T10:00:00Z'><script>var x='bad'</script></head><body><nav>Menu Home</nav><h1>Heading</h1><p>First &amp; second.</p><p>Third.</p><footer>Legal</footer></body></html>");
        assert_eq!((p.title.as_str(), p.date.as_str()), ("My page", "2026-03-04"));
        assert!(p.text.contains("First & second.") && !p.text.contains("Menu") && !p.text.contains("bad") && !p.text.contains("Legal"), "{}", p.text);
    }

    #[test]
    fn notepad_encodings_and_broken_files() {
        assert_eq!(plain(&[0xFF, 0xFE, b'h', 0, b'i', 0]), "hi");
        assert_eq!(plain(&[0xEF, 0xBB, 0xBF, b'h', b'i']), "hi");
        assert!(docx(b"not a zip").is_err() && zip_entry(b"PK\x05\x06", "x").is_none());
        assert!(pdf(b"%PDF-1.4 nonsense".to_vec()).is_err());
    }
}
