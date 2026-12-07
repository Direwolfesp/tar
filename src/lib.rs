//!
//! ## Basic tar format key notes
//! - All file objects are concatenated sequentaly through the tarball.
//! - Each file is preceded by a 512B header record.
//! - The end of a file data section must be rounded up to the neares 512B record.
//! - Padding is usually zeroed up.
//! - End of archive is marked by at least two zeroed records.
//!
//!
//! ```text
//!                                               padding to round up to 512
//!                                                           |
//!                                                           |
//! Offset 0       512                     k*512   (k+1)*512  v
//!        +--------+------------------------+--------+--------+--------+--------+
//!        |        |                        |        |    |...|........|........|
//! Memory | Header |  Data                  | Header |Data|...|........|........| End
//!        |        |                        |        |    |...|........|........|
//!        +--------+------------------------+--------+----+---+--------+--------+
//!                                                            \_________________/
//!                                                                     |
//!                                                                     |
//!                                                           two zero-filled records
//! ```
//!
//! ## Header parsing notes
//! - The information is encoded in ASCII.
//! - When a field is unused is filled with NULL bytes.
//! - Numeric fields are octal using ASCII digits with leading zeroes.
//!

mod archiver;
mod builder;
mod header;
mod utils;

use std::{
    collections::HashSet,
    fs::File,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
};

// re-export names
pub use archiver::Archiver;
pub use builder::Builder;
pub use header::Header;

const RECORD_SIZE: usize = 512;

pub fn list_archive(file: &Path, verbose: bool) -> Result<(), std::io::Error> {
    if !file.exists() {
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("Cannot open archive '{}'", file.to_string_lossy()),
        ))
    } else {
        let tar = Archiver::parse(file)?;
        tar.print_files(verbose);
        Ok(())
    }
}

pub fn extract_archive(file: &Path, dest: &Path, verbose: bool) -> Result<(), std::io::Error> {
    let mut tar = Archiver::parse(file)?;
    tar.extract_to_dir(dest, verbose)?;
    if verbose {
        log::info!("Extracted contents to '{}'", dest.display());
    }
    Ok(())
}

pub fn create_archive(files: &[PathBuf], name: &Path) -> Result<(), std::io::Error> {
    let out = File::create(name)?;
    let mut builder = Builder::new(out);
    let mut visited = HashSet::<u64>::new();

    for file in files {
        let inode = file.symlink_metadata()?.ino();

        // skip already visited files
        if !visited.insert(inode) {
            log::debug!("({}) File '{}' was already visited ", inode, file.display());
            continue;
        }

        match kind(file)? {
            Kind::File => builder.add_file(file, &mut File::open(file)?)?,
            Kind::Dir => builder.add_dir(file)?,
            Kind::Symlink => builder.add_link(file)?,
            other => unimplemented!("{:?} are not supported yet", other),
        }
    }

    builder.add_trailing_zeros()?;
    builder.flush()?;

    Ok(())
}

#[derive(Debug, Clone, Copy)]
enum Kind {
    File,
    Dir,
    Symlink,
    BlockDevice,
    CharDevice,
    Fifo,
    Socket,
}

fn kind(path: &Path) -> Result<Kind, std::io::Error> {
    let ty = path.symlink_metadata()?.file_type();

    Ok(if ty.is_file() {
        Kind::File
    } else if ty.is_dir() {
        Kind::Dir
    } else if ty.is_symlink() {
        Kind::Symlink
    } else if ty.is_block_device() {
        Kind::BlockDevice
    } else if ty.is_char_device() {
        Kind::CharDevice
    } else if ty.is_fifo() {
        Kind::Fifo
    } else if ty.is_socket() {
        Kind::Socket
    } else {
        unreachable!()
    })
}
