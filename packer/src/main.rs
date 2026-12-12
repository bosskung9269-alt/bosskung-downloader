// Builds the single-file setup:  [installer exe][tar.zst of program files][footer]
// footer (24 bytes) = total uncompressed bytes (u64 LE) + payload offset (u64 LE) + b"BKPAYLD1"
//
// usage: bk-packer <installer.exe> <out-setup.exe> <root dir> <file relative to root>...
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

const MAGIC: &[u8; 8] = b"BKPAYLD1";

fn main() -> io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 4 {
        eprintln!("usage: bk-packer <installer.exe> <out.exe> <root> <file>...");
        std::process::exit(2);
    }
    let (installer, out_path, root) = (&args[0], &args[1], Path::new(&args[2]));
    let files = &args[3..];

    let mut out = File::create(out_path)?;
    io::copy(&mut File::open(installer)?, &mut out)?;
    let offset = out.metadata()?.len();

    let mut total: u64 = 0;
    {
        let mut enc = zstd::stream::write::Encoder::new(&mut out, 19)?;
        let threads = std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(1);
        enc.multithread(threads)?;
        enc.long_distance_matching(true)?;
        let mut tar = tar::Builder::new(enc);
        for rel in files {
            let full = root.join(rel);
            total += std::fs::metadata(&full)?.len();
            let name = rel.replace('\\', "/");
            println!("  + {name}");
            tar.append_path_with_name(&full, &name)?;
        }
        tar.into_inner()?.finish()?;
    }
    out.write_all(&total.to_le_bytes())?;
    out.write_all(&offset.to_le_bytes())?;
    out.write_all(MAGIC)?;
    let size = out.metadata()?.len();
    println!(
        "setup: {out_path}  ({:.1} MB, program {:.1} MB uncompressed)",
        size as f64 / 1048576.0,
        total as f64 / 1048576.0
    );
    Ok(())
}
