//! What machines cost on Agent37, for the UI. VM compute is billed per awake minute at 2.5 times
//! the default rate of $0.80 per vCPU-month and $0.70 per GB-month of memory (730 hours a month);
//! disk and snapshot storage at $0.08 per GB-month, awake or asleep.

use super::Resources;

pub const HOURS_PER_MONTH: f64 = 730.0;
pub const CPU_USD_PER_MONTH: f64 = 0.80;
pub const MEMORY_USD_PER_GB_MONTH: f64 = 0.70;
/// VMs cost this times the default rate.
pub const VM_MULTIPLIER: f64 = 2.5;
pub const DISK_USD_PER_GB_MONTH: f64 = 0.08;
pub const SNAPSHOT_USD_PER_GB_MONTH: f64 = 0.08;
/// The disk A3Dock gives a new machine, in GB.
pub const DEFAULT_DISK_GB: u32 = 10;

/// A machine size A3Dock offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Size {
    pub id: &'static str,
    pub cpu: u32,
    pub memory_gb: u32,
    pub spec: &'static str,
}

pub const SMALL: Size = Size { id: "small", cpu: 2, memory_gb: 4, spec: "2 vCPU · 4 GB" };
pub const LARGE: Size = Size { id: "large", cpu: 4, memory_gb: 8, spec: "4 vCPU · 8 GB" };
pub const SIZES: &[Size] = &[SMALL, LARGE];

impl Size {
    /// Dollars per awake hour.
    pub fn hourly(&self) -> f64 {
        compute_hourly(self.cpu, self.memory_gb)
    }

    pub fn resources(&self, disk_gb: u32) -> Resources {
        Resources { cpu: self.cpu, memory: self.memory_gb, disk: disk_gb }
    }

    /// The size with this shape, if A3Dock offers it.
    pub fn of(resources: &Resources) -> Option<&'static Size> {
        SIZES.iter().find(|s| s.cpu == resources.cpu && s.memory_gb == resources.memory)
    }
}

pub fn size(id: &str) -> Option<&'static Size> {
    SIZES.iter().find(|s| s.id == id)
}

/// Dollars per awake hour of a VM with this shape.
pub fn compute_hourly(cpu: u32, memory_gb: u32) -> f64 {
    (f64::from(cpu) * CPU_USD_PER_MONTH + f64::from(memory_gb) * MEMORY_USD_PER_GB_MONTH) * VM_MULTIPLIER / HOURS_PER_MONTH
}

/// Dollars a month for a disk, billed whether the machine is awake or not.
pub fn disk_monthly(disk_gb: u32) -> f64 {
    f64::from(disk_gb) * DISK_USD_PER_GB_MONTH
}

pub fn disk_hourly(disk_gb: u32) -> f64 {
    disk_monthly(disk_gb) / HOURS_PER_MONTH
}

/// Dollars a month to keep a snapshot of `size_bytes` (decimal GB, as storage is sold).
pub fn snapshot_monthly(size_bytes: u64) -> f64 {
    size_bytes as f64 / 1e9 * SNAPSHOT_USD_PER_GB_MONTH
}

/// Usage's USD millionths as dollars.
pub fn usd(micros: i64) -> f64 {
    micros as f64 / 1e6
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prices_match_agent37s_published_rates() {
        // $11.00 and $22.00 a month awake around the clock.
        assert!((SMALL.hourly() * HOURS_PER_MONTH - 11.0).abs() < 1e-9);
        assert!((LARGE.hourly() * HOURS_PER_MONTH - 22.0).abs() < 1e-9);
        assert!((SMALL.hourly() - 0.01507).abs() < 1e-5);
        assert!((disk_monthly(10) - 0.80).abs() < 1e-9);
        assert!((snapshot_monthly(83_513_344) - 0.00668).abs() < 1e-5);
        assert_eq!(size("large"), Some(&LARGE));
        assert_eq!(Size::of(&Resources { cpu: 2, memory: 4, disk: 12 }), Some(&SMALL));
        assert_eq!(Size::of(&Resources { cpu: 8, memory: 32, disk: 12 }), None);
        assert_eq!(usd(26287), 0.026287);
    }
}
