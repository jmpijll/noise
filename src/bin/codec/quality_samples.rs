use anyhow::{Context, Result, ensure};
use noise_relay::native_video::quality::PLANE_BYTES;
use std::{
    fs::File,
    io::{BufWriter, Write},
    path::PathBuf,
};

pub struct Ledger(BufWriter<File>);

impl Ledger {
    pub fn open(track: u8, stage: &str) -> Result<Option<Self>> {
        if std::env::var_os("NOISE_PROBE_SAMPLE_QUALITY").is_none() {
            return Ok(None);
        }
        let dir = std::env::var_os("NOISE_PROBE_LOCAL_CLOCK_DIR")
            .context("quality samples require a private trace directory")?;
        let path = PathBuf::from(dir).join(format!("source-{track}.{stage}.nv12-samples"));
        Ok(Some(Self(BufWriter::new(File::create_new(path)?))))
    }

    pub fn record(&mut self, id: u32, samples: &[u8]) -> Result<()> {
        ensure!(
            samples.len() == 2 * PLANE_BYTES,
            "incomplete NV12 quality sample"
        );
        self.0.write_all(&id.to_le_bytes())?;
        self.0.write_all(samples)?;
        Ok(())
    }

    pub fn finish(mut self) -> Result<()> {
        self.0.flush()?;
        Ok(())
    }
}
