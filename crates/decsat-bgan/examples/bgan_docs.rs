//! Extract the documents (HTTP bodies and markup fragments) from a recorded
//! BGAN payload (`bgan-…_payload.bin`) into a folder.
//!   bgan_docs PAYLOAD.bin OUT_DIR
//! Each file is named `doc_<offset>.<ext>`; an index.csv lists status,
//! content type, size and the intact/truncated/unverified check.
use decsat_bgan::layers::files::documents;
use std::io::Write;

fn main() -> std::io::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    if a.len() != 3 {
        eprintln!("usage: bgan_docs PAYLOAD.bin OUT_DIR");
        std::process::exit(2);
    }
    let blob = std::fs::read(&a[1])?;
    let out = std::path::Path::new(&a[2]);
    std::fs::create_dir_all(out)?;
    let docs = documents(&blob);
    let mut index = std::fs::File::create(out.join("index.csv"))?;
    writeln!(index, "file,offset,status,content_type,declared,bytes,check,note")?;
    let mut intact = 0;
    for d in &docs {
        let name = d.name();
        std::fs::write(out.join(&name), &d.data)?;
        let check = d.check().as_str();
        intact += usize::from(d.intact());
        let q = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
        writeln!(
            index,
            "{name},{},{},{},{},{},{check},{}",
            d.offset,
            q(&d.status),
            q(&d.ctype),
            d.declared,
            d.data.len(),
            q(&d.note)
        )?;
    }
    println!(
        "{} documents ({intact} intact) -> {}",
        docs.len(),
        out.display()
    );
    Ok(())
}
