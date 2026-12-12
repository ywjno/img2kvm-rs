use std::env;
use std::fs::{self, File};
use std::io::IsTerminal;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{exit, Command, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use bzip2::read::MultiBzDecoder;
use clap::Parser;
use flate2::read::GzDecoder;
use lzma_rust2::{LzmaReader, XzReader};
use ruzstd::decoding::StreamingDecoder;
use zip::ZipArchive;

#[derive(Debug, Parser)]
#[command(name = "img2kvm", about = "A utility that convert disk image in Proxmox VE.")]
struct Parameter {
    /// The name of image file, e.g. openwrt-24.10.2-x86-64-generic-squashfs-combined-efi.img.
    /// Supported ending with bz2, bzip2, gz, lzma, qcow2, raw, xz, zst, and zip extensions file.
    #[arg(short = 'f', long = "image-file")]
    image_file: PathBuf,

    /// The ID of VM for Proxmox VE (100-999999999), e.g. '100'.
    #[arg(long = "vm-id", value_parser = clap::value_parser!(u32).range(100..=999999999))]
    vm_id: u32,

    /// Storage pool of Proxmox VE.
    #[arg(short = 's', long, default_value = "local-lvm")]
    storage: String,
}

static WORK_DIR: LazyLock<PathBuf> = LazyLock::new(|| env::current_dir().expect("Failed to get current directory"));

fn main() {
    let parameter = Parameter::parse();

    if let Err(e) = run(parameter) {
        eprintln!("Error: {}", e);
        exit(1);
    }
}

fn run(parameter: Parameter) -> Result<()> {
    let image_path = parameter
        .image_file
        .canonicalize()
        .context("Failed to canonicalize image path")?;

    let image_path = dunce::canonicalize(image_path).context("Failed to canonicalize with dunce")?;

    let extension = image_path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|s| s.to_lowercase())
        .context("File has no valid extension")?;

    let (processed_image_path, is_image_file) = match extension.as_str() {
        "bz2" | "bzip2" => (decompress_bz2_file(image_path)?, false),
        "gz" => (decompress_gz_file(image_path)?, false),
        "lzma" => (decompress_lzma_file(image_path)?, false),
        "xz" => (decompress_xz_file(image_path)?, false),
        "zst" | "zstd" => (decompress_zst_file(image_path)?, false),
        "zip" => (decompress_zip_file(image_path)?, false),
        "img" | "iso" | "raw" | "qcow2" => (image_path, true),
        _ => bail!("Unsupported file extension: {}", extension),
    };

    // Import disk to VM (qm importdisk auto-detects the source format and
    // converts it into the target storage's format itself)
    println!("--- importdisk...");
    let status = Command::new("qm")
        .arg("importdisk")
        .arg(parameter.vm_id.to_string())
        .arg(&processed_image_path)
        .arg(parameter.storage)
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .context("Failed to execute qm command")?;

    if !status.success() {
        bail!("qm importdisk failed. {}", status);
    }

    // Clean up temporary files (keep passthrough inputs)
    if !is_image_file {
        println!("--- remove temp file...");
        fs::remove_file(&processed_image_path).context("Failed to remove decompressed image file")?;
    }

    println!("--- success");
    Ok(())
}

/// Prints "Progress: x/y MB" while the stream is read (in place on terminals).
/// Call `finish()` after consumption.
struct ProgressReader<R> {
    inner: R,
    total: u64,
    done: u64,
    printed_done: u64,
    is_tty: bool,
    finished: bool,
    last_print: Instant,
}

impl<R> ProgressReader<R> {
    fn new(inner: R, total: u64) -> Self {
        ProgressReader {
            inner,
            total,
            done: 0,
            printed_done: 0,
            is_tty: std::io::stdout().is_terminal(),
            finished: false,
            last_print: Instant::now() - Duration::from_millis(200),
        }
    }

    fn finish(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        if self.is_tty {
            if (self.printed_done * 10) / (1024 * 1024) != (self.done * 10) / (1024 * 1024) {
                self.print_progress(true);
            } else {
                println!();
            }
        } else if self.done > 0 {
            self.print_progress(true);
        }
    }

    fn print_progress(&mut self, newline: bool) {
        let done_mb = self.done as f64 / (1024.0 * 1024.0);
        let total_mb = self.total as f64 / (1024.0 * 1024.0);
        if newline {
            if self.is_tty {
                print!("\rProgress: {done_mb:.1}/{total_mb:.1} MB\n");
            } else {
                println!("Progress: {done_mb:.1}/{total_mb:.1} MB");
            }
        } else {
            print!("\rProgress: {done_mb:.1}/{total_mb:.1} MB");
        }
        self.printed_done = self.done;
        let _ = std::io::stdout().flush();
    }
}

impl<R: Read> Read for ProgressReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.done += n as u64;

        if n == 0 {
            self.finish();
        } else if self.is_tty && self.last_print.elapsed() >= Duration::from_millis(100) {
            self.last_print = Instant::now();
            self.print_progress(false);
        }

        Ok(n)
    }
}

fn decompress_bz2_file(file_path: PathBuf) -> Result<PathBuf> {
    println!("decompress bz2 file {}...", file_path.display());

    let file = File::open(&file_path).with_context(|| format!("Failed to open bz2 file: {}", file_path.display()))?;
    let total = file
        .metadata()
        .with_context(|| format!("Failed to get metadata of bz2 file: {}", file_path.display()))?
        .len();
    let mut progress = ProgressReader::new(file, total);
    let mut decoder = MultiBzDecoder::new(&mut progress);

    let mut buffer = Vec::new();
    decoder
        .read_to_end(&mut buffer)
        .context("Failed to decompress bz2 file")?;
    drop(decoder);
    progress.finish();

    let file_stem = file_path.file_stem().context("Failed to get file stem from bz2 file")?;
    let image_path = WORK_DIR.join(file_stem);

    let mut image_file = File::create(&image_path)
        .with_context(|| format!("Failed to create decompressed file: {}", image_path.display()))?;
    image_file
        .write_all(&buffer)
        .context("Failed to write decompressed data")?;

    Ok(image_path)
}

fn decompress_gz_file(file_path: PathBuf) -> Result<PathBuf> {
    println!("decompress gz file {}...", file_path.display());

    let file = File::open(&file_path).with_context(|| format!("Failed to open gz file: {}", file_path.display()))?;
    let total = file
        .metadata()
        .with_context(|| format!("Failed to get metadata of gz file: {}", file_path.display()))?
        .len();
    let mut progress = ProgressReader::new(file, total);
    let mut decoder = GzDecoder::new(&mut progress);

    let mut buffer = Vec::new();
    decoder
        .read_to_end(&mut buffer)
        .context("Failed to decompress gz file")?;
    drop(decoder);
    progress.finish();

    let file_stem = file_path.file_stem().context("Failed to get file stem from gz file")?;
    let image_path = WORK_DIR.join(file_stem);

    let mut image_file = File::create(&image_path)
        .with_context(|| format!("Failed to create decompressed file: {}", image_path.display()))?;
    image_file
        .write_all(&buffer)
        .context("Failed to write decompressed data")?;

    Ok(image_path)
}

fn decompress_xz_file(file_path: PathBuf) -> Result<PathBuf> {
    println!("decompress xz file {}...", file_path.display());

    let file = File::open(&file_path).with_context(|| format!("Failed to open xz file: {}", file_path.display()))?;
    let total = file
        .metadata()
        .with_context(|| format!("Failed to get metadata of xz file: {}", file_path.display()))?
        .len();
    let mut progress = ProgressReader::new(file, total);
    let mut reader = XzReader::new(&mut progress, true);

    let mut buffer = Vec::new();
    reader
        .read_to_end(&mut buffer)
        .context("Failed to decompress xz file")?;
    drop(reader);
    progress.finish();

    let file_stem = file_path.file_stem().context("Failed to get file stem from xz file")?;
    let image_path = WORK_DIR.join(file_stem);

    let mut image_file = File::create(&image_path)
        .with_context(|| format!("Failed to create decompressed file: {}", image_path.display()))?;
    image_file
        .write_all(&buffer)
        .context("Failed to write decompressed data")?;

    Ok(image_path)
}

fn decompress_lzma_file(file_path: PathBuf) -> Result<PathBuf> {
    println!("decompress lzma file {}...", file_path.display());

    let file = File::open(&file_path).with_context(|| format!("Failed to open lzma file: {}", file_path.display()))?;
    let total = file
        .metadata()
        .with_context(|| format!("Failed to get metadata of lzma file: {}", file_path.display()))?
        .len();
    let mut progress = ProgressReader::new(file, total);
    let mut reader =
        LzmaReader::new_mem_limit(&mut progress, 64 * 1_024, None).context("Failed to create LZMA reader")?;

    let mut buffer = Vec::new();
    reader
        .read_to_end(&mut buffer)
        .context("Failed to decompress lzma file")?;
    drop(reader);
    progress.finish();

    let file_stem = file_path
        .file_stem()
        .context("Failed to get file stem from lzma file")?;
    let image_path = WORK_DIR.join(file_stem);

    let mut image_file = File::create(&image_path)
        .with_context(|| format!("Failed to create decompressed file: {}", image_path.display()))?;
    image_file
        .write_all(&buffer)
        .context("Failed to write decompressed data")?;

    Ok(image_path)
}

fn decompress_zst_file(file_path: PathBuf) -> Result<PathBuf> {
    println!("decompress zst file {}...", file_path.display());

    let file = File::open(&file_path).with_context(|| format!("Failed to open zst file: {}", file_path.display()))?;
    let total = file
        .metadata()
        .with_context(|| format!("Failed to get metadata of zst file: {}", file_path.display()))?
        .len();
    let mut progress = ProgressReader::new(file, total);
    let mut decoder = StreamingDecoder::new(&mut progress).context("Failed to create zst decoder")?;

    let mut buffer = Vec::new();
    decoder
        .read_to_end(&mut buffer)
        .context("Failed to decompress zst file")?;
    drop(decoder);
    progress.finish();

    let file_stem = file_path.file_stem().context("Failed to get file stem from zst file")?;
    let image_path = WORK_DIR.join(file_stem);

    let mut image_file = File::create(&image_path)
        .with_context(|| format!("Failed to create decompressed file: {}", image_path.display()))?;
    image_file
        .write_all(&buffer)
        .context("Failed to write decompressed data")?;

    Ok(image_path)
}

fn decompress_zip_file(file_path: PathBuf) -> Result<PathBuf> {
    println!("decompress zip file {}...", file_path.display());

    let file = File::open(&file_path).with_context(|| format!("Failed to open zip file: {}", file_path.display()))?;
    let mut archive = ZipArchive::new(&file).context("Failed to read zip archive")?;

    if archive.is_empty() {
        bail!("ZIP file is empty");
    }

    let entity = archive
        .by_index(0)
        .context("Failed to access first file in ZIP archive")?;

    let file_stem = file_path.file_stem().context("Failed to get file stem from zip file")?;
    let image_path = WORK_DIR.join(file_stem);

    let mut extracted_file = File::create(&image_path)
        .with_context(|| format!("Failed to create extracted file: {}", image_path.display()))?;

    let total = entity.size();
    let mut progress = ProgressReader::new(entity, total);
    std::io::copy(&mut progress, &mut extracted_file).context("Failed to extract file from ZIP archive")?;
    progress.finish();

    Ok(image_path)
}
