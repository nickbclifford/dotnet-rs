//! Criterion cannot estimate a sample whose total is zero. Keep absence distinct
//! from a measured zero, and reject any iteration without a percentile.

#[derive(Debug, PartialEq, Eq)]
pub enum PauseUnavailable {
    NoObservations,
    ZeroSample,
}

#[derive(Default)]
pub struct PauseTotal {
    total_us: u64,
    observations: u64,
    missing: bool,
}

impl PauseTotal {
    pub fn add(&mut self, samples: u64, p99_us: u64) -> Result<(), PauseUnavailable> {
        if samples == 0 {
            self.missing = true;
            return Err(PauseUnavailable::NoObservations);
        }
        self.observations += 1;
        self.total_us = self.total_us.saturating_add(p99_us);
        Ok(())
    }

    pub fn finish(self) -> Result<u64, PauseUnavailable> {
        if self.missing || self.observations == 0 {
            Err(PauseUnavailable::NoObservations)
        } else if self.total_us == 0 {
            Err(PauseUnavailable::ZeroSample)
        } else {
            Ok(self.total_us)
        }
    }
}
