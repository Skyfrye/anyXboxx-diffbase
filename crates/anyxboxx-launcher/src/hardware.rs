//! What the launch reads of the PC's hardware, and the switches it scales from it. The NVIDIA set
//! (`profiles.toml` windows-nvidia, `anyxboxx::run::DIFFBASE`) was tuned on a 16 GB card and a
//! processor of 16 logical threads; on a smaller card its reservations spill into the PC's memory
//! (a 12 GB RTX 4070: 6 GB shared, 1.8 fps) and on fewer threads its workers oversubscribe the
//! processor. So the card reservations, the texture room and the worker counts follow the card's
//! dedicated memory and the logical thread count, and are the set's own values at 16 GB and 16
//! threads (and above: larger machines are not measured). The ray-traced lighting is the default
//! only with DXR 1.1 and 12 GB or more. DLSS (and its ray reconstruction) runs only on an NVIDIA
//! RTX of the 40 series or later ([`dlss_class_card`], the engine's own pick); other cards keep the
//! title's upscaler.

use std::collections::BTreeMap;

use crate::env::Pair;

pub const CARD_BUFFERS_MB: &str = "VICTORY_CARD_BUFFERS_MB";
pub const CARD_WINDOWS_MB: &str = "VICTORY_CARD_WINDOWS_MB";
pub const TEXTURE_ROOM_PERCENT: &str = "VICTORY_TEXTURE_ROOM_PERCENT";
pub const THIN_THREADS: &str = "VICTORY_THIN_THREADS";
pub const UNDER_THREADS: &str = "VICTORY_UNDER_THREADS";
pub const LAND_THREADS: &str = "VICTORY_LAND_THREADS";

/// The card memory and thread count the set was tuned with: its values are kept there and above.
pub const TUNED_VRAM_GB: u32 = 16;
pub const TUNED_THREADS: u32 = 16;
/// The smallest card the reservations scale down to (below it they stay at their floor).
pub const FLOOR_VRAM_GB: u32 = 8;
/// The card memory the ray-traced lighting needs to be the default.
pub const RT_DEFAULT_VRAM_GB: u32 = 12;

/// The PC as the launch sees it; `None` where it could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Hardware {
    /// The card has DXR 1.1 (`host::dxr_1_1`).
    pub dxr: Option<bool>,
    /// The main card's dedicated memory, in MiB (DXGI's `DedicatedVideoMemory`).
    pub vram_mb: Option<u64>,
    /// Logical processor threads.
    pub threads: Option<u32>,
    /// The main card is an NVIDIA RTX of the 40 series or later ([`dlss_class_card`]): DLSS and
    /// ray reconstruction run there; `None` when no card was read.
    pub dlss_card: Option<bool>,
}

impl Hardware {
    /// The machine the set was tuned and measured on (RTX 5080 16 GB, Ryzen 7 9800X3D 8c/16t).
    #[cfg(test)]
    pub const TUNED: Hardware = Hardware {
        dxr: Some(true),
        vram_mb: Some(16 * 1024),
        threads: Some(16),
        dlss_card: Some(true),
    };

    /// This PC, read once ([`Hardware::detect`]) and remembered: the plan is made every frame the
    /// advanced panel shows it.
    pub fn current() -> Hardware {
        static READ: std::sync::OnceLock<Hardware> = std::sync::OnceLock::new();
        *READ.get_or_init(Hardware::detect)
    }

    /// Reads this PC: DXR 1.1 of the default adapter, the main adapter's memory, the threads.
    pub fn detect() -> Hardware {
        let main = crate::host::enumerate_adapters()
            .ok()
            .and_then(|adapters| crate::host::main_adapter(&adapters).cloned());
        Hardware {
            dxr: crate::host::dxr_1_1(),
            vram_mb: main.as_ref().map(|a| a.dedicated_video_memory >> 20),
            dlss_card: main.as_ref().map(|a| dlss_class_card(a.vendor_id, &a.name)),
            threads: std::thread::available_parallelism()
                .ok()
                .and_then(|n| u32::try_from(n.get()).ok()),
        }
    }

    /// The card's memory in whole GB, rounded (a 16 GB card reports a little under 16 GiB).
    pub fn vram_gb(&self) -> Option<u32> {
        self.vram_mb
            .and_then(|mb| u32::try_from((mb + 512) / 1024).ok())
            .filter(|&gb| gb > 0)
    }

    /// Ray tracing on the RT cores is the default lighting: DXR 1.1 and 12 GB or more of card
    /// memory, both known.
    pub fn rt_by_default(&self) -> bool {
        self.dxr == Some(true) && self.vram_gb().is_some_and(|gb| gb >= RT_DEFAULT_VRAM_GB)
    }

    /// DLSS runs on this card: an RTX 40 or later, or a card that could not be read (the user's
    /// choice then stands); not on older NVIDIA cards, AMD or Intel.
    pub fn takes_dlss(&self) -> bool {
        self.dlss_card != Some(false)
    }

    /// One line for the log and `--print-env`.
    pub fn describe(&self) -> String {
        let vram = self
            .vram_gb()
            .map_or("unknown".to_string(), |gb| format!("{gb} GB"));
        let threads = self
            .threads
            .map_or("unknown".to_string(), |n| n.to_string());
        let dxr = self
            .dxr
            .map_or("unknown", |on| if on { "yes" } else { "no" });
        let dlss = self
            .dlss_card
            .map_or("unknown", |on| if on { "yes" } else { "no" });
        format!("card memory {vram}, {threads} logical threads, DXR 1.1 {dxr}, RTX 40+ {dlss}")
    }
}

/// Whether a card of this PCI vendor and name gets DLSS Super Resolution and Ray Reconstruction:
/// an NVIDIA GeForce/RTX of the 40 series or later (Ada, Blackwell and after; the workstation
/// "RTX ... Ada" and "RTX PRO" ones too). The engine's own test (`victory-gpu` `dlss.rs`
/// `dlss_class_card`), so the launcher and the exe's auto pick agree.
pub fn dlss_class_card(vendor: u32, name: &str) -> bool {
    if vendor != crate::host::VENDOR_NVIDIA {
        return false;
    }
    let up = name.to_ascii_uppercase();
    if up.contains(" ADA") || up.contains("BLACKWELL") || up.contains("RTX PRO") {
        return true;
    }
    // "RTX 4090", "RTX 5080 Laptop GPU", "RTX 4060 Ti": the series is the number's thousands.
    let Some(at) = up.find("RTX") else {
        return false;
    };
    let digits: String = up[at + 3..]
        .trim_start()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.len() == 4 && digits[..2].parse::<u32>().is_ok_and(|series| series >= 40)
}

/// The card reservations for `gb` of card memory: the set's 1536 MB of buffer copies and 1024 MB
/// of draw-data windows at 16 GB and above, 768 and 384 at 12 GB, 512 and 256 at 8 GB and below,
/// in lines between, in steps of 64 MB. (A tester's 12 GB card with 1024 and 512 lost the device
/// after 14 minutes with its memory at 97% of the budget and 6 GB in the PC's, 2026-11-28.)
pub fn card_reservations(gb: u32) -> (u32, u32) {
    let gb = gb.clamp(FLOOR_VRAM_GB, TUNED_VRAM_GB);
    let mid = RT_DEFAULT_VRAM_GB;
    let line = |at8: u32, at12: u32, at16: u32| {
        let mb = if gb <= mid {
            at8 + (at12 - at8) * (gb - FLOOR_VRAM_GB) / (mid - FLOOR_VRAM_GB)
        } else {
            at12 + (at16 - at12) * (gb - mid) / (TUNED_VRAM_GB - mid)
        };
        mb / 64 * 64
    };
    (line(512, 768, 1536), line(256, 384, 1024))
}

/// The room left for textures: 96% of the card's budget at 16 GB and above, 80% at 12 GB and
/// below (the card stays within its budget with room for the RT structures), 88% between.
pub fn texture_room(gb: u32) -> u32 {
    match gb {
        g if g >= TUNED_VRAM_GB => 96,
        g if g <= RT_DEFAULT_VRAM_GB => 80,
        _ => 88,
    }
}

/// The worker counts (thin, under, land) for `threads` logical threads: the set's 12, 8 and 6 at
/// 16 threads and above; fewer threads, fewer workers (12 threads: 8, 6 and 4), each at least 1
/// and never more than the threads less 2.
pub fn workers(threads: u32) -> (u32, u32, u32) {
    let n = threads.min(TUNED_THREADS);
    let most = n.saturating_sub(2).max(1);
    let fit = |count: u32| count.clamp(1, most);
    (fit(n.saturating_sub(4)), fit(n / 2), fit(n * 3 / 8))
}

/// The values the hardware gives the switches `profile` sets (only those: a profile without card
/// reservations or worker counts keeps VIctory's own); unknown hardware keeps the profile's.
pub fn scaled(profile: &BTreeMap<String, String>, hw: &Hardware) -> Vec<Pair> {
    let mut pairs: Vec<Pair> = Vec::new();
    let mut put = |name: &str, value: u32| {
        if profile.contains_key(name) {
            pairs.push((name.to_string(), value.to_string()));
        }
    };
    if let Some(gb) = hw.vram_gb() {
        let (buffers, windows) = card_reservations(gb);
        put(CARD_BUFFERS_MB, buffers);
        put(CARD_WINDOWS_MB, windows);
        put(TEXTURE_ROOM_PERCENT, texture_room(gb));
    }
    if let Some(threads) = hw.threads {
        let (thin, under, land) = workers(threads);
        put(THIN_THREADS, thin);
        put(UNDER_THREADS, under);
        put(LAND_THREADS, land);
    }
    pairs
}

/// The scaled values as one line (`NAME=value ...`), for the log and `--print-env`.
pub fn describe_scaled(pairs: &[Pair]) -> String {
    if pairs.is_empty() {
        return "none (the profile's own values)".to_string();
    }
    pairs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(table: &[(&str, &str)], name: &str) -> u32 {
        table
            .iter()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v.parse().expect("a number"))
            .expect("set")
    }

    fn diffbase() -> BTreeMap<String, String> {
        anyxboxx::run::DIFFBASE
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    fn get(pairs: &[Pair], name: &str) -> Option<u32> {
        pairs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.parse().expect("a number"))
    }

    /// On the machine the set was tuned on, every scaled value is the set's own.
    #[test]
    fn the_tuned_machine_keeps_the_sets_values() {
        let pairs = scaled(&diffbase(), &Hardware::TUNED);
        assert_eq!(pairs.len(), 6);
        for (name, wanted) in &pairs {
            assert_eq!(
                value(anyxboxx::run::DIFFBASE, name).to_string(),
                *wanted,
                "{name}"
            );
        }
        // An RTX 5080 reports a little under 16 GiB.
        let rtx_5080 = Hardware {
            vram_mb: Some(16_303),
            ..Hardware::TUNED
        };
        assert_eq!(scaled(&diffbase(), &rtx_5080), pairs);
    }

    #[test]
    fn the_card_reservations_follow_the_cards_memory() {
        assert_eq!(card_reservations(16), (1536, 1024));
        assert_eq!(card_reservations(24), (1536, 1024));
        assert_eq!(card_reservations(12), (768, 384));
        assert_eq!(card_reservations(14), (1152, 704));
        assert_eq!(card_reservations(10), (640, 320));
        assert_eq!(card_reservations(8), (512, 256));
        assert_eq!(card_reservations(6), (512, 256));
        for gb in 6..=24 {
            let (b, w) = card_reservations(gb);
            let (b2, w2) = card_reservations(gb + 1);
            assert!(b <= b2 && w <= w2, "{gb}");
            assert_eq!((b % 64, w % 64), (0, 0));
        }
        assert_eq!(texture_room(16), 96);
        assert_eq!(texture_room(24), 96);
        assert_eq!(texture_room(12), 80);
        assert_eq!(texture_room(8), 80);
        assert_eq!(texture_room(14), 88);
    }

    #[test]
    fn the_workers_follow_the_thread_count() {
        assert_eq!(workers(16), (12, 8, 6));
        assert_eq!(workers(32), (12, 8, 6));
        assert_eq!(workers(12), (8, 6, 4));
        assert_eq!(workers(8), (4, 4, 3));
        assert_eq!(workers(4), (1, 2, 1));
        assert_eq!(workers(2), (1, 1, 1));
        for n in 3..=32 {
            let (thin, under, land) = workers(n);
            let most = n.min(16) - 2;
            assert!(thin <= most && under <= most && land <= most, "{n}");
            assert!(thin >= 1 && under >= 1 && land >= 1, "{n}");
        }
    }

    /// The tester's machine of 2026-11-28: RTX 4070 12 GB, Ryzen 5 7600 (12 threads).
    #[test]
    fn a_12_gb_card_and_12_threads_get_smaller_values_and_no_rt_by_default_below_12_gb() {
        let rtx_4070 = Hardware {
            dxr: Some(true),
            vram_mb: Some(12_282),
            threads: Some(12),
            dlss_card: Some(true),
        };
        let pairs = scaled(&diffbase(), &rtx_4070);
        assert_eq!(get(&pairs, CARD_BUFFERS_MB), Some(768));
        assert_eq!(get(&pairs, CARD_WINDOWS_MB), Some(384));
        assert_eq!(get(&pairs, TEXTURE_ROOM_PERCENT), Some(80));
        assert_eq!(get(&pairs, THIN_THREADS), Some(8));
        assert_eq!(get(&pairs, UNDER_THREADS), Some(6));
        assert_eq!(get(&pairs, LAND_THREADS), Some(4));
        assert!(rtx_4070.rt_by_default());
        let eight = Hardware {
            vram_mb: Some(8 * 1024),
            ..rtx_4070
        };
        assert!(!eight.rt_by_default());
        assert!(
            !Hardware {
                dxr: None,
                ..Hardware::TUNED
            }
            .rt_by_default()
        );
        assert!(
            !Hardware {
                vram_mb: None,
                ..Hardware::TUNED
            }
            .rt_by_default()
        );
        assert!(Hardware::TUNED.rt_by_default());
    }

    #[test]
    fn unknown_hardware_and_other_profiles_keep_their_values() {
        assert!(scaled(&diffbase(), &Hardware::default()).is_empty());
        let amd: BTreeMap<String, String> = anyxboxx::run::TUNED
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        let small = Hardware {
            dxr: Some(true),
            vram_mb: Some(8 * 1024),
            threads: Some(8),
            dlss_card: Some(false),
        };
        assert!(scaled(&amd, &small).is_empty());
    }

    #[test]
    fn the_description_says_what_was_read() {
        assert_eq!(
            Hardware::TUNED.describe(),
            "card memory 16 GB, 16 logical threads, DXR 1.1 yes, RTX 40+ yes"
        );
        assert_eq!(
            Hardware::default().describe(),
            "card memory unknown, unknown logical threads, DXR 1.1 unknown, RTX 40+ unknown"
        );
    }

    /// The engine's cards: RTX 40 and later (and the Ada and Blackwell workstation cards) take
    /// DLSS; RTX 30 and older, GTX, the RTX A series and other vendors keep the title's upscaler.
    #[test]
    fn dlss_runs_on_rtx_40_and_later() {
        let nv = crate::host::VENDOR_NVIDIA;
        for name in [
            "NVIDIA GeForce RTX 5080",
            "NVIDIA GeForce RTX 4060 Ti",
            "NVIDIA GeForce RTX 4090 Laptop GPU",
            "NVIDIA RTX 6000 Ada Generation",
            "NVIDIA RTX PRO 6000 Blackwell",
        ] {
            assert!(dlss_class_card(nv, name), "{name}");
        }
        for name in [
            "NVIDIA GeForce RTX 3080",
            "NVIDIA GeForce RTX 2060",
            "NVIDIA GeForce GTX 1080 Ti",
            "NVIDIA RTX A6000",
        ] {
            assert!(!dlss_class_card(nv, name), "{name}");
        }
        assert!(!dlss_class_card(crate::host::VENDOR_AMD, "AMD Radeon RX 7900 XTX"));
        assert!(Hardware::TUNED.takes_dlss());
        assert!(Hardware::default().takes_dlss());
        assert!(
            !Hardware {
                dlss_card: Some(false),
                ..Hardware::TUNED
            }
            .takes_dlss()
        );
    }
}
