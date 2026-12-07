use std::{
    io::{BufWriter, Read, Write},
    path::Path,
};

use crate::Header;

pub struct Builder<W: Write> {
    out: BufWriter<W>,
}

impl<W: Write> Builder<W> {
    pub fn new(out: W) -> Self {
        Self {
            out: BufWriter::new(out),
        }
    }

    pub fn add_file<P, R>(&mut self, name: P, file: &mut R) -> std::io::Result<()>
    where
        R: Read,
        P: AsRef<Path>,
    {
        assert!(name.as_ref().is_file());
        log::debug!("adding a file {:#?}", name.as_ref());
        let header = Header::new(&name);
        let bytes = header.as_bytes();
        self.out.write_all(&bytes)?;

        let copied = std::io::copy(file, &mut self.out)? as usize;

        let rem = copied % crate::RECORD_SIZE;

        if rem != 0 {
            let padd = crate::RECORD_SIZE - rem;
            let zeros = [0u8; crate::RECORD_SIZE];
            self.out.write_all(&zeros[..padd])?;
        }

        Ok(())
    }

    pub fn add_link<P>(&mut self, name: P) -> Result<(), std::io::Error>
    where
        P: AsRef<Path>,
    {
        let name = name.as_ref();
        assert!(name.is_symlink());
        let target = name.read_link()?;
        let _link_meta = name.symlink_metadata()?;
        log::debug!("adding a symlink {:#?} -> {}", name, target.display());
        todo!("add link")
    }

    pub fn add_dir<P>(&mut self, name: P) -> Result<(), std::io::Error>
    where
        P: AsRef<Path>,
    {
        assert!(name.as_ref().is_dir());
        log::debug!("adding a dir {:#?}", name.as_ref());
        todo!("add dir")
    }

    pub fn add_trailing_zeros(&mut self) -> Result<(), std::io::Error> {
        let zeros = [0u8; crate::RECORD_SIZE];
        self.out.write_all(&zeros)?;
        self.out.write_all(&zeros)?;
        Ok(())
    }

    pub fn flush(&mut self) -> Result<(), std::io::Error> {
        self.out.flush()
    }
}
