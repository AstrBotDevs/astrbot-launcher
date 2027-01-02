mod entry;
mod path;
mod tar;
mod zip;

use std::fs;
use std::io::Write as _;
use std::path::Path;

use flate2::Compression;
use flate2::write::GzEncoder;

fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
    let file = fs::File::create(path).expect("create zip file");
    let mut writer = ::zip::ZipWriter::new(file);
    let options = ::zip::write::SimpleFileOptions::default()
        .compression_method(::zip::CompressionMethod::Deflated);
    for (name, data) in entries {
        if name.ends_with('/') {
            writer.add_directory(*name, options).expect("add directory");
        } else {
            writer.start_file(*name, options).expect("start file");
            writer.write_all(data).expect("write file data");
        }
    }
    writer.finish().expect("finish zip");
}

fn write_zip_with_symlink(path: &Path, files: &[(&str, &[u8])], link_name: &str, target: &str) {
    let file = fs::File::create(path).expect("create zip file");
    let mut writer = ::zip::ZipWriter::new(file);
    let options = ::zip::write::SimpleFileOptions::default();
    for (name, data) in files {
        writer.start_file(*name, options).expect("start file");
        writer.write_all(data).expect("write file data");
    }
    let link_options = ::zip::write::SimpleFileOptions::default()
        .system(::zip::System::Unix)
        .external_attributes(0o120777 << 16);
    writer
        .start_file(link_name, link_options)
        .expect("start symlink entry");
    writer
        .write_all(target.as_bytes())
        .expect("write symlink target");
    writer.finish().expect("finish zip");
}

/// Append a raw ustar entry without `tar::Builder` path sanitization so tests
/// can construct malicious archives containing `..`, absolute, or drive paths.
fn append_raw_tar_entry(
    tar_bytes: &mut Vec<u8>,
    name: &[u8],
    link_name: &[u8],
    typeflag: u8,
    data: &[u8],
) {
    let mut header = [0_u8; 512];
    let name_len = name.len().min(100);
    header[..name_len].copy_from_slice(&name[..name_len]);

    let mode = b"0000644\0";
    header[100..108].copy_from_slice(mode);
    header[108..116].copy_from_slice(b"0000000\0");
    header[116..124].copy_from_slice(b"0000000\0");

    let size_field = format!("{:011o}\0", if typeflag == b'0' { data.len() } else { 0 });
    header[124..136].copy_from_slice(size_field.as_bytes());
    header[136..148].copy_from_slice(b"00000000000\0");
    header[148..156].copy_from_slice(b"        ");
    header[156] = typeflag;

    let link_len = link_name.len().min(100);
    header[157..157 + link_len].copy_from_slice(&link_name[..link_len]);
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");

    let checksum: u32 = header.iter().map(|&b| u32::from(b)).sum();
    let checksum_field = format!("{checksum:06o}\0 ");
    header[148..156].copy_from_slice(checksum_field.as_bytes());

    tar_bytes.extend_from_slice(&header);
    if typeflag == b'0' {
        tar_bytes.extend_from_slice(data);
        let padding = (512 - (data.len() % 512)) % 512;
        tar_bytes.resize(tar_bytes.len() + padding, 0);
    }
}

type RawTarEntry<'a> = (&'a [u8], &'a [u8], u8, &'a [u8]);

fn write_tar_gz(path: &Path, entries: &[RawTarEntry<'_>]) {
    let file = fs::File::create(path).expect("create tar.gz file");
    let mut encoder = GzEncoder::new(file, Compression::default());
    let mut tar_bytes = Vec::new();
    for (name, link_name, typeflag, data) in entries {
        append_raw_tar_entry(&mut tar_bytes, name, link_name, *typeflag, data);
    }
    tar_bytes.resize(tar_bytes.len() + 1024, 0);
    encoder.write_all(&tar_bytes).expect("write tar data");
    encoder.finish().expect("finish gzip");
}

fn symlinks_supported() -> bool {
    let temp = tempfile::tempdir().expect("tempdir");
    let target = temp.path().join("target.txt");
    let link = temp.path().join("link.txt");
    fs::write(&target, b"ok").expect("write target");
    #[cfg(unix)]
    let result = std::os::unix::fs::symlink(&target, &link);
    #[cfg(windows)]
    let result = std::os::windows::fs::symlink_file(&target, &link);
    #[cfg(not(any(unix, windows)))]
    let result: std::io::Result<()> = Err(std::io::Error::other("unsupported"));
    result.is_ok()
}
