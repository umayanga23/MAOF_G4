//! Real files in a temporary folder: read, search, change, delete.
use knowledge::Library;
use std::fs;
use std::io::Write;

fn temp(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("maof-knowledge-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("files/sub")).unwrap();
    dir
}

/// A .docx as Word writes it: a ZIP with one compressed document.
fn docx(body: &str) -> Vec<u8> {
    let xml = format!("<?xml version=\"1.0\"?><w:document xmlns:w=\"w\"><w:body>{body}</w:body></w:document>");
    let mut z = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    z.write_all(xml.as_bytes()).unwrap();
    let (data, name) = (z.finish().unwrap(), b"word/document.xml");
    let sizes = |out: &mut Vec<u8>| {
        out.extend([0u8; 8]); // time, date, checksum
        out.extend((data.len() as u32).to_le_bytes());
        out.extend((xml.len() as u32).to_le_bytes());
        out.extend((name.len() as u16).to_le_bytes());
        out.extend(0u16.to_le_bytes());
    };
    let mut out = b"PK\x03\x04\x14\0\0\0\x08\0".to_vec();
    sizes(&mut out);
    out.extend(name);
    out.extend(&data);
    let directory = out.len() as u32;
    out.extend(b"PK\x01\x02\x14\0\x14\0\0\0\x08\0");
    sizes(&mut out);
    out.extend([0u8; 14]); // note, disk, attributes, offset 0
    out.extend(name);
    let size = out.len() as u32 - directory;
    out.extend(b"PK\x05\x06\0\0\0\0\x01\0\x01\0");
    out.extend(size.to_le_bytes());
    out.extend(directory.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out
}

/// A one-page PDF with a line of text.
fn pdf(line: &str) -> Vec<u8> {
    let stream = format!("BT /F1 12 Tf 72 720 Td ({line}) Tj ET");
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_owned(),
        format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_owned(),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut at = vec![];
    for (i, o) in objects.iter().enumerate() {
        at.push(out.len());
        out.extend(format!("{} 0 obj\n{o}\nendobj\n", i + 1).bytes());
    }
    let start = out.len();
    out.extend(b"xref\n0 6\n0000000000 65535 f \n");
    for a in at {
        out.extend(format!("{a:010} 00000 n \n").bytes());
    }
    out.extend(format!("trailer << /Size 6 /Root 1 0 R >>\nstartxref\n{start}\n%%EOF").bytes());
    out
}

#[test]
fn every_kind_of_file_is_found_updated_and_forgotten() {
    let dir = temp("kinds");
    let files = dir.join("files");
    fs::write(files.join("refunds.md"), "# Refunds\n\nCustomers may return shoes within 45 days with a receipt.").unwrap();
    fs::write(files.join("sub/contract.docx"), docx("<w:p><w:r><w:t>The lease ends on 3 May &amp; renews yearly.</w:t></w:r></w:p>")).unwrap();
    fs::write(files.join("manual.pdf"), pdf("The boiler pressure must stay below three bar")).unwrap();
    fs::write(files.join("sinhala.txt"), "ගෙවීම් ප්‍රතිපත්තිය අනුව මාසිකව ගෙවිය යුතුය.").unwrap();
    fs::write(files.join("broken.pdf"), "%PDF-1.4 nothing").unwrap();
    fs::write(files.join("photo.jpg"), "x").unwrap();
    fs::create_dir_all(files.join("node_modules")).unwrap();
    fs::write(files.join("node_modules/readme.md"), "return shoes receipt").unwrap();

    let lib = Library::open(&dir.join("library.db")).unwrap();
    lib.add(&[files.clone(), files.clone()]).unwrap();
    assert_eq!(lib.scan().unwrap(), 5);
    let s = lib.sources().unwrap();
    assert_eq!((s.len(), s[0].files, s[0].problems.len()), (1, 4, 1));
    let first = |q: &str| lib.search(q, 4).unwrap().first().map(|h| h.file.clone()).unwrap_or_default();
    assert_eq!(first("How many days to return shoes?"), "refunds.md");
    assert_eq!(first("when does the lease end"), "contract.docx");
    assert!(lib.search("lease ends", 1).unwrap()[0].text.contains("May & renews"));
    assert_eq!(first("maximum boiler pressure"), "manual.pdf");
    assert_eq!(first("ගෙවීම් ප්‍රතිපත්තිය"), "sinhala.txt");
    // Nothing about this: no answer is better than a wrong one.
    assert!(lib.search("football world cup winner", 4).unwrap().is_empty());
    // Signs in a question are not search commands.
    assert!(lib.search("\"NEAR( AND * return-shoes: ^", 4).is_ok());

    assert_eq!(lib.scan().unwrap(), 0, "unchanged files are not read again");
    fs::write(files.join("refunds.md"), "Customers may return shoes within 90 days, no receipt needed.").unwrap();
    fs::remove_file(files.join("manual.pdf")).unwrap();
    assert_eq!(lib.scan().unwrap(), 2);
    let found = lib.search("return shoes", 4).unwrap();
    assert!(found.len() == 1 && found[0].text.contains("90 days"));
    assert!(lib.search("boiler pressure", 4).unwrap().is_empty());

    // An unplugged drive does not empty the library.
    fs::rename(&files, dir.join("away")).unwrap();
    assert_eq!(lib.scan().unwrap(), 0);
    assert!(lib.sources().unwrap()[0].missing && lib.search("return shoes", 4).unwrap().len() == 1);
    lib.remove(s[0].id).unwrap();
    assert!(lib.search("return shoes", 4).unwrap().is_empty() && dir.join("away/refunds.md").exists());
    drop(lib);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_long_file_can_be_read_part_by_part() {
    let dir = temp("long");
    let file = dir.join("files/Long report.txt");
    fs::write(&file, (0..600).map(|i| format!("Line {i} of the report. ")).collect::<String>()).unwrap();
    let lib = Library::open(&dir.join("library.db")).unwrap();
    lib.add(&[file]).unwrap();
    lib.scan().unwrap();
    let one = lib.read("long REPORT", 1, 2).unwrap();
    assert!(one.len() == 2 && one[0].text.starts_with("Line 0 ") && one[0].parts > 10);
    let last = lib.read("Long report.txt", one[0].parts, 5).unwrap();
    assert!(last.len() == 1 && last[0].text.contains("Line 599"));
    assert!(lib.read("other", 1, 1).unwrap().is_empty() && lib.read("", 1, 1).unwrap().is_empty());
    assert_eq!(lib.names(5).unwrap()[0].0, "Long report.txt");
    drop(lib);
    let _ = fs::remove_dir_all(&dir);
}
