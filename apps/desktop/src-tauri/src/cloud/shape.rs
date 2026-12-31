//! Launch profiles and usage units shared by the provider adapters.
use super::Resources;

/// The disk A3Dock gives a new small machine, in GB.
pub const DEFAULT_DISK_GB: u32 = SMALL.disk_gb;

/// A machine size A3Dock offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Size {
    pub id: &'static str,
    pub cpu: u32,
    pub memory_gb: u32,
    /// The disk a new machine of this size gets, in GB.
    pub disk_gb: u32,
    /// The most its disk grows to, on its own or when the user adds space, in GB.
    pub max_disk_gb: u32,
    pub spec: &'static str,
}

pub const SMALL: Size = Size { id: "small", cpu: 2, memory_gb: 4, disk_gb: 10, max_disk_gb: 30, spec: "2 vCPU · 4 GB" };
/// Twice the small size in every dimension.
pub const LARGE: Size = Size { id: "large", cpu: 4, memory_gb: 8, disk_gb: 20, max_disk_gb: 60, spec: "4 vCPU · 8 GB" };
pub const SIZES: &[Size] = &[SMALL, LARGE];

impl Size {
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

/// Usage's USD millionths as dollars.
pub fn usd(micros: i64) -> f64 {
    micros as f64 / 1e6
}
