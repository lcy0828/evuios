//! Concurrent STA+AP frequency planner & DFS diagnostics for Tesla Wi-Fi radios
//! (`iw dev wlan0 link` + `iw phy info`).

use crate::config::WifiBand;

const PREFERRED_5GHZ_UNII3: [u32; 5] = [5745, 5765, 5785, 5805, 5825];
const PREFERRED_5GHZ_UNII1: [u32; 4] = [5180, 5200, 5220, 5240];
const PREFERRED_2GHZ: [u32; 3] = [2437, 2412, 2462];

#[derive(Debug, PartialEq, Eq)]
pub enum PlanError {
    NoConcurrency,
    NoChannel,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RadioDiagnostics {
    pub station_ssid: Option<String>,
    pub station_freq_mhz: u32,
    pub station_channel: u8,
    pub station_is_dfs: bool,
    pub concurrent_channels: u32,
    pub available_channels_5g: Vec<u8>,
    pub available_channels_24g: Vec<u8>,
}

pub fn diagnose(station: &str, phy: &str) -> RadioDiagnostics {
    let concurrent_channels = concurrent_channels(phy);
    let usable = usable_frequencies(phy);
    let mut available_channels_5g = Vec::new();
    let mut available_channels_24g = Vec::new();
    for &f in &usable {
        let ch = freq_to_channel(f);
        if ch == 0 {
            continue;
        }
        if f >= 5000 {
            if !available_channels_5g.contains(&ch) {
                available_channels_5g.push(ch);
            }
        } else if !available_channels_24g.contains(&ch) {
            available_channels_24g.push(ch);
        }
    }
    available_channels_5g.sort_unstable();
    available_channels_24g.sort_unstable();
    let station_ssid = station_ssid(station);
    let station_freq_mhz = station_frequency(station).unwrap_or(0);
    let station_channel = if station_freq_mhz > 0 {
        freq_to_channel(station_freq_mhz)
    } else {
        0
    };
    let station_is_dfs = station_freq_mhz >= 5000
        && (!usable.contains(&station_freq_mhz) || is_dfs_frequency(station_freq_mhz));
    RadioDiagnostics {
        station_ssid,
        station_freq_mhz,
        station_channel,
        station_is_dfs,
        concurrent_channels,
        available_channels_5g,
        available_channels_24g,
    }
}

pub fn channel_to_freq(ch: u8) -> Option<u32> {
    match ch {
        1..=13 => Some(2407 + u32::from(ch) * 5),
        14 => Some(2484),
        36..=177 => Some(5000 + u32::from(ch) * 5),
        _ => None,
    }
}

pub fn plan_with_prefs(station: &str, phy: &str, band: WifiBand, preferred_channel: u8) -> Result<Vec<u32>, PlanError> {
    let base = plan(station, phy)?;
    let usable = usable_frequencies(phy);
    let mut filtered: Vec<u32> = match band {
        WifiBand::Auto => base,
        WifiBand::Band5g => base.into_iter().filter(|&f| f >= 5000).collect(),
        WifiBand::Band24g => base.into_iter().filter(|&f| f < 5000).collect(),
    };
    // If owner explicitly forced 2.4 GHz or 5 GHz and STA wasn't on that band, still try usable band channels when multi-channel or STA disconnected.
    if filtered.is_empty() && (station_frequency(station).is_none() || concurrent_channels(phy) >= 2) {
        let pool: &[u32] = match band {
            WifiBand::Band24g => &PREFERRED_2GHZ,
            WifiBand::Band5g => &PREFERRED_5GHZ_UNII3,
            WifiBand::Auto => &[],
        };
        for &f in pool {
            if usable.contains(&f) && !filtered.contains(&f) {
                filtered.push(f);
            }
        }
        if band == WifiBand::Band5g {
            for &f in &PREFERRED_5GHZ_UNII1 {
                if usable.contains(&f) && !filtered.contains(&f) {
                    filtered.push(f);
                }
            }
        }
    }
    if preferred_channel > 0
        && let Some(pf) = channel_to_freq(preferred_channel)
        && usable.contains(&pf)
    {
        let band_ok = match band {
            WifiBand::Auto => true,
            WifiBand::Band5g => pf >= 5000,
            WifiBand::Band24g => pf < 5000,
        };
        let sta_ok = station_frequency(station).is_none_or(|sf| sf == pf || concurrent_channels(phy) >= 2);
        if band_ok && sta_ok {
            filtered.retain(|&f| f != pf);
            filtered.insert(0, pf);
        }
    }
    if filtered.is_empty() {
        Err(PlanError::NoChannel)
    } else {
        Ok(filtered)
    }
}

pub fn plan(station: &str, phy: &str) -> Result<Vec<u32>, PlanError> {
    let channels = concurrent_channels(phy);
    if channels == 0 {
        return Err(PlanError::NoConcurrency);
    }
    let usable = usable_frequencies(phy);
    let best = |wanted: &[u32]| wanted.iter().copied().find(|f| usable.contains(f));
    let best5_high = best(&PREFERRED_5GHZ_UNII3);
    let best5_low = best(&PREFERRED_5GHZ_UNII1);
    let best5 = best5_high.or(best5_low);
    let best2 = best(&PREFERRED_2GHZ);
    let mut list: Vec<u32> = Vec::new();
    let mut push_unique = |opt: Option<u32>| {
        if let Some(f) = opt
            && !list.contains(&f)
        {
            list.push(f);
        }
    };
    match station_frequency(station) {
        None => {
            // Try both UNII-3 (ch 149-165) and UNII-1 (ch 36-48) 5 GHz before falling back to 2.4 GHz.
            push_unique(best5_high);
            push_unique(best5_low);
            push_unique(best2);
        }
        Some(f) => {
            let same = usable.contains(&f).then_some(f);
            let multi = channels >= 2;
            if f >= 5000 {
                push_unique(same);
                if multi {
                    // If STA is on a 5 GHz DFS/no-IR channel (`same` is None), try non-DFS 5 GHz first
                    // (works on dual-5GHz / MCC chips) and automatically fall back to 2.4 GHz on RSDB-only chips.
                    if same.is_none() {
                        push_unique(best5_high);
                        push_unique(best5_low);
                    }
                    push_unique(best2);
                }
            } else {
                if multi {
                    push_unique(best5_high);
                    push_unique(best5_low);
                }
                push_unique(same);
            }
            let _ = best5;
        }
    }
    if list.is_empty() { Err(PlanError::NoChannel) } else { Ok(list) }
}

fn station_ssid(link: &str) -> Option<String> {
    link.lines()
        .find_map(|l| l.trim().strip_prefix("SSID:"))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn station_frequency(link: &str) -> Option<u32> {
    link.lines().find_map(|l| l.trim().strip_prefix("freq:")).and_then(mhz)
}

fn is_dfs_frequency(mhz: u32) -> bool {
    (5260..=5720).contains(&mhz)
}

pub fn freq_to_channel(mhz: u32) -> u8 {
    match mhz {
        2412..=2472 => ((mhz - 2407) / 5) as u8,
        2484 => 14,
        5180..=5885 => ((mhz - 5000) / 5) as u8,
        _ => 0,
    }
}

fn mhz(text: &str) -> Option<u32> {
    text.trim().parse::<f64>().ok().map(|f| f as u32)
}

fn usable_frequencies(phy: &str) -> Vec<u32> {
    phy.lines()
        .filter(|l| !["disabled", "no IR", "radar", "passive"].iter().any(|flag| l.contains(flag)))
        .filter_map(|l| l.trim().strip_prefix("* ")?.split_once(" MHz [").and_then(|(f, _)| mhz(f)))
        .collect()
}

fn concurrent_channels(phy: &str) -> u32 {
    let Some((_, rest)) = phy.split_once("valid interface combinations:") else { return 0 };
    let text: Vec<&str> = rest.lines().skip(1).take_while(|l| l.starts_with("\t\t")).map(str::trim).collect();
    let number_after = |s: &str, key: &str| -> u32 {
        let digits = s.split_once(key).map_or("", |(_, r)| r).trim_start();
        digits.split(|c: char| !c.is_ascii_digit()).next().unwrap_or("").parse().unwrap_or(0)
    };
    let mut most = 0;
    for combination in text.join(" ").split("* #{").skip(1) {
        let limits: Vec<(&str, u32)> =
            combination.split("#{").filter_map(|p| p.split_once('}')).map(|(modes, r)| (modes, number_after(r, "<="))).collect();
        let having = |mode: &str| {
            let mode = mode.to_owned();
            limits.iter().position(move |(modes, n)| *n > 0 && modes.split([',', ' ']).any(|m| m == mode))
        };
        if let (Some(sta), Some(ap)) = (having("managed"), having("AP"))
            && (sta != ap || limits[sta].1 >= 2)
            && number_after(combination, "total <=") >= 2
        {
            most = most.max(number_after(combination, "#channels <="));
        }
    }
    most
}

#[cfg(test)]
mod tests {
    use super::*;

    const SINGLE_CHANNEL: &str = "\tvalid interface combinations:\n\t\t * #{ managed } <= 1, #{ AP } <= 1,\n\t\t   total <= 2, #channels <= 1\n\tHT Capability overrides:\n";
    const DUAL_BAND: &str = "\tvalid interface combinations:\n\t\t * #{ managed } <= 2, #{ AP } <= 2,\n\t\t   total <= 4, #channels <= 2\n\tHT Capability overrides:\n";
    const CHANNELS: &str = "\t\tFrequencies:\n\t\t\t* 2412 MHz [1] (20.0 dBm)\n\t\t\t* 2437 MHz [6] (20.0 dBm)\n\t\t\t* 5180 MHz [36] (20.0 dBm)\n\t\t\t* 5260 MHz [52] (20.0 dBm) (radar detection)\n\t\t\t* 5745.0 MHz [149] (30.0 dBm)\n";

    #[test]
    fn plans_5ghz_first_and_respects_station_channel_and_dfs() {
        let phy = format!("Wiphy phy0\n{CHANNELS}{DUAL_BAND}");
        assert_eq!(plan("Not connected.\n", &phy).unwrap(), [5745, 5180, 2437]);
        assert_eq!(plan("Connected\n\tfreq: 5180.0\n", &phy).unwrap(), [5180, 2437]);
        // On a 5 GHz DFS channel with #channels >= 2, tries non-DFS 5 GHz before falling back to 2.4 GHz.
        assert_eq!(
            plan("Connected to aa:bb\n\tSSID: Home-5G\n\tfreq: 5260\n", &phy).unwrap(),
            [5745, 5180, 2437]
        );
        let d = diagnose("Connected to aa:bb\n\tSSID: Home-5G\n\tfreq: 5260\n", &phy);
        assert_eq!(d.station_ssid.as_deref(), Some("Home-5G"));
        assert_eq!(d.station_channel, 52);
        assert!(d.station_is_dfs);
        assert_eq!(d.concurrent_channels, 2);

        // Single-channel chip on DFS returns NoChannel with clear diagnosis.
        let single_phy = format!("Wiphy phy0\n{CHANNELS}{SINGLE_CHANNEL}");
        assert_eq!(plan("Connected\n\tfreq: 5260\n", &single_phy), Err(PlanError::NoChannel));
        let d_single = diagnose("Connected\n\tSSID: Home-5G\n\tfreq: 5260\n", &single_phy);
        assert!(d_single.station_is_dfs && d_single.concurrent_channels == 1);
    }
}
