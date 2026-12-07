use std::{
    fmt::Debug,
    fs::{self, Permissions},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};

use crate::{RECORD_SIZE, utils};

use chrono::{DateTime, Local, TimeZone, Utc};
use thiserror::Error;

/// Generic Header compatible with Unix V7 Old header and POSIX 1988 extension.
/// Not compatible with: POSIX 2001, GNU Tar
#[derive(Debug)]
pub struct Header {
    /// File path and name
    pub path: PathBuf,

    /// File mode (octal)
    pub mode: fs::Permissions,

    /// Owner's numeric user ID (octal)
    pub uid: u32,

    /// Group's numeric user ID (octal)
    pub gid: u32,

    /// File size in bytes (octal)
    pub file_size: u64,

    /// Last modification time in numeric Unix time format (octal)
    pub mtime: DateTime<Utc>,

    /// Checksum for header record
    checksum: u64,

    /// File type
    pub type_flag: TypeFlag,

    /// Name of linked file.
    ///
    /// If several files with the same name appear in a tar archive, only the first one is
    /// archived as a normal file; the rest are archived as hard links, with the
    /// "name of linked file" field set to the first one's name. On extraction,
    /// such hard links should be recreated in the file system.
    pub linked_file: Option<String>,

    /// Only present for post 1988 POSIX IEEE standard archives.
    /// Must check for the presence of "ustar\0" at offset 257
    posix_header: Option<Posix1988Header>,
}

impl Default for Header {
    fn default() -> Self {
        Self {
            path: Default::default(),
            mode: Permissions::from_mode(0o666),
            uid: Default::default(),
            gid: Default::default(),
            file_size: Default::default(),
            mtime: Default::default(),
            checksum: Default::default(),
            type_flag: Default::default(),
            linked_file: Default::default(),
            posix_header: Default::default(),
        }
    }
}

#[derive(Debug, Error)]
pub enum ParseError {
    #[error("Failed to read archive: {0}")]
    FileOpenError(#[from] std::io::Error),

    #[error("Failed to parse octal ascii number: {0}")]
    InvalidNumber(#[from] std::num::ParseIntError),

    #[error("File object contains and invalid type flag: {0}")]
    BadFileTypeFlag(#[from] TypeFlagError),

    #[error("Missing primary field: {0}")]
    MissingField(String),

    #[error("Failed to verify header, is the file corrupted?")]
    ChecksumFailed,

    #[error("Header is empty, usually means EOF")]
    EmptyHeader,
}

impl From<ParseError> for std::io::Error {
    fn from(value: ParseError) -> Self {
        std::io::Error::new(std::io::ErrorKind::InvalidData, value)
    }
}

impl Header {
    pub fn new<P: AsRef<Path>>(file: P) -> Self {
        let stat = fs::metadata(&file).unwrap();

        let mut header = Self {
            path: PathBuf::from(file.as_ref()),
            type_flag: TypeFlag::from(&stat),
            mode: stat.permissions(),
            uid: stat.uid(),
            gid: stat.gid(),
            file_size: stat.size(),
            mtime: DateTime::from_timestamp_secs(stat.mtime()).unwrap(),
            ..Default::default()
        };

        let mut bytes = header.as_bytes();
        bytes[148..156].fill(b' ');

        let (sum_unsigned, _) = calculate_checksum(&bytes);
        header.checksum = sum_unsigned;

        header
    }

    pub fn as_bytes(&self) -> [u8; RECORD_SIZE] {
        let mut buf = [0u8; RECORD_SIZE];

        // TODO: handle long paths
        let path_bytes = {
            let path = self.path.as_path().as_os_str().as_bytes();
            if path.len() > 100 { &path[..100] } else { path }
        };
        utils::put_bytes(&mut buf[FieldRange::Path], path_bytes);
        utils::put_number(&mut buf[FieldRange::Mode], self.mode.mode());
        utils::put_number(&mut buf[FieldRange::Uid], self.uid);
        utils::put_number(&mut buf[FieldRange::Gid], self.gid);
        utils::put_number(&mut buf[FieldRange::FileSize], self.file_size);
        utils::put_number(&mut buf[FieldRange::Mtime], self.mtime.timestamp());
        utils::put_number(&mut buf[FieldRange::Checksum], self.checksum);
        buf[FieldRange::Typeflag][0] = self.type_flag.as_byte();
        buf[FieldRange::Ustar].copy_from_slice(b"ustar\0");
        buf[FieldRange::Version].copy_from_slice(b"00");
        utils::put_string(&mut buf[FieldRange::Owner], self.owner().unwrap_or(" "));
        utils::put_string(&mut buf[FieldRange::Group], self.group().unwrap_or(" "));

        if let Some(link) = &self.linked_file {
            utils::put_string(&mut buf[FieldRange::Linked], link);
        } else {
            buf[FieldRange::Linked].fill(b'\0');
        }

        buf
    }

    pub fn parse(bytes: &[u8; RECORD_SIZE], long_path: Option<String>) -> Result<Self, ParseError> {
        if bytes.iter().all(|&b| b == 0) {
            return Err(ParseError::EmptyHeader);
        }

        // PATH
        let path_string = utils::get_string(&bytes[FieldRange::Path])
            .ok_or(ParseError::MissingField("path".into()))?;
        let mut path = PathBuf::from(path_string);

        // If long path is present (L extension), we must
        // use this new long path instead of the old one, as
        // it will be truncated to the first 100 characters
        if let Some(long_path) = long_path {
            path.clear();
            path.push(long_path.trim_ascii());
        }

        // MODE
        let mode_raw = utils::get_number(&bytes[FieldRange::Mode])
            .ok_or(ParseError::MissingField("mode".into()))?;
        let mode = fs::Permissions::from_mode(mode_raw);

        // UID
        let uid = utils::get_number(&bytes[FieldRange::Uid])
            .ok_or(ParseError::MissingField("uid".into()))?;

        // GID
        let gid = utils::get_number(&bytes[FieldRange::Gid])
            .ok_or(ParseError::MissingField("gid".into()))?;

        // FILE SIZE
        let file_size = utils::get_number(&bytes[FieldRange::FileSize])
            .ok_or(ParseError::MissingField("file size".into()))?;

        // MTIME
        let mtime_seconds = utils::get_number(&bytes[FieldRange::Mtime])
            .ok_or(ParseError::MissingField("mtime".into()))?;
        let mtime = Utc
            .timestamp_opt(mtime_seconds, 0)
            .single()
            .expect("Invalid mtime unix time");

        // CHECKSUM
        let checksum: u64 = utils::get_number(&bytes[FieldRange::Checksum])
            .ok_or(ParseError::MissingField("checksum".into()))?;

        // TYPE FLAG
        let flag_byte = &bytes[FieldRange::Typeflag];
        let type_flag = TypeFlag::try_new(flag_byte[0])?;

        // LINKED FILE
        let linked_file: Option<String> = utils::get_string(&bytes[FieldRange::Linked]);

        // POSIX HEADER (optional, common case)
        let posix_header = Posix1988Header::from_record(bytes)?;

        let header = Header {
            path,
            mode,
            uid,
            gid,
            file_size,
            mtime,
            checksum,
            type_flag,
            linked_file,
            posix_header,
        };

        if header.verify_checksum(bytes) {
            Ok(header)
        } else {
            Err(ParseError::ChecksumFailed)
        }
    }

    /// get file owner user name
    pub fn owner(&self) -> Option<&str> {
        if let Some(posix) = &self.posix_header {
            posix.owner.as_deref()
        } else {
            None
        }
    }

    /// get file owner group name
    pub fn group(&self) -> Option<&str> {
        if let Some(posix) = &self.posix_header {
            posix.group.as_deref()
        } else {
            None
        }
    }

    /// If present, this must be prepended before the regular path name
    fn prefix(&self) -> Option<&str> {
        if let Some(posix) = &self.posix_header {
            posix.filename_prefix.as_deref()
        } else {
            None
        }
    }

    /// Constructs the path name of the file, taking into account
    /// for extra prefixex that might be present if the filename is too large
    pub fn path(&self) -> PathBuf {
        let mut path = PathBuf::new();

        if let Some(prefix) = self.prefix() {
            path.push(prefix);
        }

        path.push(&self.path);

        path
    }

    /// Formats file size in the appropiate filesize unit: B, KB, MB, GB
    pub fn display_size(&self) -> String {
        let size = self.file_size;
        if size >= 1_000_000_000 {
            format!("{:.1} GB", size as f64 / 1_000_000_000_f64)
        } else if size >= 1_000_000 {
            format!("{:.1} MB", size as f64 / 1_000_000_f64)
        } else if size >= 1_000 {
            format!("{:.1} KB", size as f64 / 1000_f64)
        } else {
            format!("{} B", size)
        }
    }

    /// Get file path formated as string
    pub fn display_name(&self) -> String {
        let path = self.path().as_path().display().to_string();
        match self.type_flag {
            TypeFlag::SymLink => {
                let target = self
                    .linked_file
                    .as_ref()
                    .expect("must be present for symlinks");
                format!("{} -> {}", path, target)
            }
            _ => path,
        }
    }

    /// Formats the file mtime with the local timezone
    pub fn display_modified(&self) -> String {
        let local_time: DateTime<Local> = self.mtime.into();
        local_time.format("%d/%m/%Y %H:%M").to_string()
    }

    /// Formats the file permission bits with the classical
    /// rwx representation
    pub fn display_permissions(&self) -> String {
        let mut mode_fmt = String::with_capacity(9);
        let mode = self.mode.mode();

        for i in (0..=8).rev() {
            let bit = 1 << i;
            if mode & bit != 0 {
                mode_fmt.push(match i % 3 {
                    2 => 'r',
                    1 => 'w',
                    0 => 'x',
                    _ => unreachable!(),
                });
            } else {
                mode_fmt.push('-');
            }
        }

        mode_fmt
    }

    /// Returs a bool indicating if the checksum is valid.
    ///
    /// To compute the checksum:
    /// - set the checksum field to all spaces,
    /// - then sum all bytes in the header using unsigned arithmetic.
    ///
    /// Note that many early implementations of tar used signed arithmetic
    /// for the checksum field, which can cause interoperability problems when
    /// transferring archives between systems. Modern robust readers compute the
    /// checksum both ways and accept the header if either computation matches.
    fn verify_checksum(&self, raw_header: &[u8; RECORD_SIZE]) -> bool {
        let mut raw_header: [u8; RECORD_SIZE] = *raw_header;
        raw_header[148..156].fill(b' ');
        let (sum_unsigned, sum_signed) = calculate_checksum(&raw_header);
        self.checksum as i64 == sum_signed || self.checksum == sum_unsigned
    }
}

fn calculate_checksum(bytes: &[u8; RECORD_SIZE]) -> (u64, i64) {
    assert!(bytes[FieldRange::Checksum].iter().all(|b| *b == b' '));
    let sum_unsigned: u64 = bytes.iter().map(|x| *x as u64).sum();
    let sum_signed: i64 = bytes.iter().map(|x| *x as i64).sum();
    (sum_unsigned, sum_signed)
}

#[allow(dead_code)]
#[derive(Debug)]
/// Mostly a POSIX 1988 Header
struct Posix1988Header {
    /// Ustar version, "00"
    version: u16,

    /// Owner user name
    owner: Option<String>,

    /// Owner group name
    group: Option<String>,

    /// Device major number
    device_major: Option<u32>,

    /// Device minor number
    device_minor: Option<u32>,

    /// Filename prefix
    filename_prefix: Option<String>,
}

impl Posix1988Header {
    pub fn from_record(bytes: &[u8; RECORD_SIZE]) -> Result<Option<Self>, ParseError> {
        // must be present for a valid 1988 header
        let ustar_magic = &bytes[FieldRange::Ustar];
        if ustar_magic != b"ustar\0" {
            return Ok(None);
        }

        let version = &bytes[FieldRange::Version];
        if version != b"00" {
            return Err(ParseError::MissingField(String::from(
                "POSIX 1988 version missing",
            )));
        }

        // OWNER
        let owner: Option<String> = utils::get_string(&bytes[FieldRange::Owner]);

        // GROUP
        let group: Option<String> = utils::get_string(&bytes[FieldRange::Group]);

        // MAJOR
        let device_major: Option<u32> = utils::get_number(&bytes[FieldRange::Major]);

        // MINOR
        let device_minor: Option<u32> = utils::get_number(&bytes[FieldRange::Minor]);

        // FILENAME PREFIX
        let filename_prefix: Option<String> = utils::get_string(&bytes[FieldRange::FilenamePrefix]);

        Ok(Some(Posix1988Header {
            version: 0,
            owner,
            group,
            device_major,
            device_minor,
            filename_prefix,
        }))
    }
}

/// Helper enum to convert Tar header fields into valid
/// ranges inside a 512B header. Ex: `&raw_bytes[FieldRange::Path]`
pub enum FieldRange {
    Path,
    Mode,
    Uid,
    Gid,
    FileSize,
    Mtime,
    Checksum,
    Typeflag,
    Linked,
    Ustar,
    Version,
    Owner,
    Group,
    Major,
    Minor,
    FilenamePrefix,
}

impl std::ops::Index<FieldRange> for [u8] {
    type Output = [u8];

    fn index(&self, index: FieldRange) -> &Self::Output {
        match index {
            FieldRange::Path => &self[0..100],
            FieldRange::Mode => &self[100..108],
            FieldRange::Uid => &self[108..116],
            FieldRange::Gid => &self[116..124],
            FieldRange::FileSize => &self[124..136],
            FieldRange::Mtime => &self[136..148],
            FieldRange::Checksum => &self[148..156],
            FieldRange::Typeflag => &self[156..157],
            FieldRange::Linked => &self[157..257],
            FieldRange::Ustar => &self[257..263],
            FieldRange::Version => &self[263..265],
            FieldRange::Owner => &self[265..297],
            FieldRange::Group => &self[297..329],
            FieldRange::Major => &self[329..337],
            FieldRange::Minor => &self[337..345],
            FieldRange::FilenamePrefix => &self[345..500],
        }
    }
}

impl std::ops::IndexMut<FieldRange> for [u8] {
    fn index_mut(&mut self, index: FieldRange) -> &mut [u8] {
        match index {
            FieldRange::Path => &mut self[0..100],
            FieldRange::Mode => &mut self[100..108],
            FieldRange::Uid => &mut self[108..116],
            FieldRange::Gid => &mut self[116..124],
            FieldRange::FileSize => &mut self[124..136],
            FieldRange::Mtime => &mut self[136..148],
            FieldRange::Checksum => &mut self[148..156],
            FieldRange::Typeflag => &mut self[156..157],
            FieldRange::Linked => &mut self[157..257],
            FieldRange::Ustar => &mut self[257..263],
            FieldRange::Version => &mut self[263..265],
            FieldRange::Owner => &mut self[265..297],
            FieldRange::Group => &mut self[297..329],
            FieldRange::Major => &mut self[329..337],
            FieldRange::Minor => &mut self[337..345],
            FieldRange::FilenamePrefix => &mut self[345..500],
        }
    }
}

/// Its also compatible with the old pre-posix file flag
#[derive(Debug, PartialEq, Copy, Clone, Default)]
pub enum TypeFlag {
    #[default]
    NormalFile,
    HardLink,
    SymLink,
    CharDev,
    BlockDev,
    Directory,
    Fifo,
    GlobalExtHeader,
    ExtHeader,
    LongPathName,
}

impl From<TypeFlag> for String {
    fn from(val: TypeFlag) -> Self {
        match val {
            TypeFlag::HardLink | TypeFlag::NormalFile => "file".into(),
            TypeFlag::SymLink => "symlink".into(),
            TypeFlag::CharDev => "char device".into(),
            TypeFlag::BlockDev => "block device".into(),
            TypeFlag::Directory => "dir".into(),
            TypeFlag::Fifo => "fifo".into(),
            TypeFlag::LongPathName => "???".into(),
            TypeFlag::GlobalExtHeader => unimplemented!("global extended header"),
            TypeFlag::ExtHeader => unimplemented!("extended header"),
        }
    }
}

impl From<&fs::Metadata> for TypeFlag {
    fn from(value: &fs::Metadata) -> Self {
        if value.is_file() {
            Self::NormalFile
        } else if value.is_dir() {
            Self::Directory
        } else if value.is_symlink() {
            Self::SymLink
        } else {
            Self::NormalFile
        }
    }
}

#[derive(Error, Debug)]
pub enum TypeFlagError {
    #[error("Unknown type flag '{0}'. Could mean an error or a perhaps a newly standarized flag")]
    UnrecognizedType(u8),

    #[error("Unimplemented vendor extension '{0}'")]
    VendorExtension(u8),
}

impl TypeFlag {
    /// Parses a TypeFlag from a byte.
    /// Returns an error for unhandled flags.
    pub fn try_new(byte: u8) -> Result<Self, TypeFlagError> {
        match byte {
            // treat contiguous file as regurar file
            b'\0' | b'0' | b'7' => Ok(TypeFlag::NormalFile),
            b'1' => Ok(TypeFlag::HardLink),
            b'2' => Ok(TypeFlag::SymLink),
            b'3' => Ok(TypeFlag::CharDev),
            b'4' => Ok(TypeFlag::BlockDev),
            b'5' => Ok(TypeFlag::Directory),
            b'6' => Ok(TypeFlag::Fifo),
            b'g' => Ok(TypeFlag::GlobalExtHeader),
            b'x' => Ok(TypeFlag::ExtHeader),
            b'L' => Ok(TypeFlag::LongPathName),
            b'A'..=b'Z' => Err(TypeFlagError::VendorExtension(byte)),
            _ => Err(TypeFlagError::UnrecognizedType(byte)),
        }
    }

    pub fn as_byte(&self) -> u8 {
        match *self {
            TypeFlag::NormalFile => b'0',
            TypeFlag::HardLink => b'1',
            TypeFlag::SymLink => b'2',
            TypeFlag::CharDev => b'3',
            TypeFlag::BlockDev => b'4',
            TypeFlag::Directory => b'5',
            TypeFlag::Fifo => b'6',
            TypeFlag::GlobalExtHeader => b'g',
            TypeFlag::ExtHeader => b'x',
            TypeFlag::LongPathName => b'L',
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use chrono::Datelike;

    #[test]
    fn parse_header() {
        let header_bytes: [u8; RECORD_SIZE] = [
            0x64, 0x65, 0x76, 0x6c, 0x6f, 0x67, 0x2e, 0x74, 0x78, 0x74, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x30, 0x30, 0x30, 0x30, 0x36, 0x34, 0x34, 0x00, 0x30, 0x30, 0x30, 0x31,
            0x37, 0x35, 0x30, 0x00, 0x30, 0x30, 0x30, 0x31, 0x37, 0x35, 0x30, 0x00, 0x30, 0x30,
            0x30, 0x30, 0x30, 0x30, 0x30, 0x31, 0x36, 0x33, 0x36, 0x00, 0x31, 0x35, 0x31, 0x36,
            0x32, 0x37, 0x37, 0x32, 0x36, 0x35, 0x35, 0x00, 0x30, 0x31, 0x31, 0x35, 0x35, 0x35,
            0x00, 0x20, 0x30, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x75, 0x73, 0x74, 0x61, 0x72, 0x20, 0x20, 0x00, 0x64,
            0x69, 0x72, 0x65, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x64, 0x69, 0x72, 0x65, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];

        // Contains info for:
        // -rw-r--r-- dire/dire       926 2026-03-31 18:26 devlog.txt
        let header = Header::parse(&header_bytes, None).unwrap();
        assert_eq!("devlog.txt", header.path.to_string_lossy());
        assert_eq!(926, header.file_size);
        assert_eq!(Some("dire"), header.owner());
        assert_eq!(Some("dire"), header.group());
        assert_eq!("644", format!("{:o}", header.mode.mode()));
        assert_eq!(2026, header.mtime.year());
        assert_eq!(3, header.mtime.month());
        assert_eq!(31, header.mtime.day());
    }
}
