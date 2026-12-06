use super::Result;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

pub(super) fn verify(path: &Path, architecture: &str) -> Result<()> {
    let mut image = File::open(path)?;
    let length = image.metadata()?.len();
    let dos = read_at::<64>(&mut image, 0)?;
    if &dos[..2] != b"MZ" {
        return Err("Expected a Windows DOS header".into());
    }
    let pe_offset = u64::from(u32_at(&dos, 0x3c));
    let header = read_at::<24>(&mut image, pe_offset)?;
    let machine = match architecture {
        "x86_64" => 0x8664,
        "arm64" => 0xaa64,
        _ => return Err("Unsupported Windows release architecture".into()),
    };
    if &header[..4] != b"PE\0\0" || u16_at(&header, 4) != machine {
        return Err("Windows executable differs from its declared architecture".into());
    }
    let section_count = u16_at(&header, 6);
    let optional_size = u64::from(u16_at(&header, 20));
    if !(1..=96).contains(&section_count) || optional_size < 128 {
        return Err("Malformed Windows executable headers".into());
    }
    let optional_offset = pe_offset + 24;
    let optional = read_at::<128>(&mut image, optional_offset)?;
    if u16_at(&optional, 0) != 0x20b || u32_at(&optional, 108) < 2 {
        return Err("Expected a 64-bit Windows executable with import directories".into());
    }
    let imports = u32_at(&optional, 120);
    if imports == 0 {
        return Ok(());
    }

    let mut sections = Vec::new();
    for index in 0..section_count {
        let offset = optional_offset + optional_size + u64::from(index) * 40;
        let section = read_at::<40>(&mut image, offset)?;
        sections.push((
            u32_at(&section, 12),
            u32_at(&section, 16),
            u32_at(&section, 20),
        ));
    }
    let offset = |rva: u32| -> Result<u64> {
        sections
            .iter()
            .find_map(|&(address, size, offset)| {
                let delta = rva.checked_sub(address)?;
                let file = u64::from(offset) + u64::from(delta);
                (delta < size && file < length).then_some(file)
            })
            .ok_or_else(|| "Windows import address has no backed section".into())
    };
    let table = offset(imports)?;
    for index in 0..4096 {
        let descriptor = read_at::<20>(&mut image, table + index * 20)?;
        if descriptor.iter().all(|byte| *byte == 0) {
            return Ok(());
        }
        let name = offset(u32_at(&descriptor, 12))?;
        image.seek(SeekFrom::Start(name))?;
        let mut bytes = Vec::new();
        (&mut image).take(256).read_to_end(&mut bytes)?;
        let end = bytes
            .iter()
            .position(|byte| *byte == 0)
            .ok_or("Unterminated Windows import name")?;
        let library = std::str::from_utf8(&bytes[..end])?.to_ascii_lowercase();
        if ["vcruntime", "msvcp", "api-ms-win-crt-"]
            .iter()
            .any(|prefix| library.starts_with(prefix))
            || library == "ucrtbase.dll"
        {
            return Err(format!("Windows executable requires external C runtime {library}").into());
        }
    }
    Err("Windows import table exceeds its bound".into())
}

fn read_at<const N: usize>(image: &mut File, offset: u64) -> Result<[u8; N]> {
    image.seek(SeekFrom::Start(offset))?;
    let mut bytes = [0; N];
    image.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_external_windows_crt_and_wrong_architecture() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut image = [0; 512];
        image[..2].copy_from_slice(b"MZ");
        image[0x3c] = 0x40;
        image[0x40..0x44].copy_from_slice(b"PE\0\0");
        image[0x44..0x46].copy_from_slice(&0x8664_u16.to_le_bytes());
        image[0x46] = 1;
        image[0x54] = 128;
        let optional = 0x58;
        image[optional..optional + 2].copy_from_slice(&0x20b_u16.to_le_bytes());
        image[optional + 108] = 2;
        image[optional + 120..optional + 124].copy_from_slice(&0x1000_u32.to_le_bytes());
        let section = optional + 128;
        image[section + 12..section + 16].copy_from_slice(&0x1000_u32.to_le_bytes());
        image[section + 16..section + 20].copy_from_slice(&256_u32.to_le_bytes());
        image[section + 20..section + 24].copy_from_slice(&256_u32.to_le_bytes());
        image[268..272].copy_from_slice(&0x1050_u32.to_le_bytes());
        image[336..348].copy_from_slice(b"kernel32.dll");
        std::fs::write(file.path(), image).unwrap();
        assert!(verify(file.path(), "x86_64").is_ok());
        assert!(verify(file.path(), "arm64").is_err());
        image[336..351].copy_from_slice(b"vcruntime.dll\0\0");
        std::fs::write(file.path(), image).unwrap();
        assert!(
            verify(file.path(), "x86_64")
                .unwrap_err()
                .to_string()
                .contains("external C runtime")
        );
    }
}
