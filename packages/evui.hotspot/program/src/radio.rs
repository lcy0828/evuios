//! Concurrent STA+AP frequency planner for Tesla Wi-Fi radios (`iw dev wlan0 link` + `iw phy info`).

const PREFERRED_5GHZ: [u32; 9] = [5745, 5765, 5785, 5805, 5825, 5180, 5200, 5220, 5240];
const PREFERRED_2GHZ: [u32; 3] = [2437, 2412, 2462];

#[derive(Debug, PartialEq, Eq)]
pub enum PlanError {
    NoConcurrency,
    NoChannel,
}

pub fn plan(station: &str, phy: &str) -> Result<Vec<u32>, PlanError> {
    let channels = concurrent_channels(phy);
    if channels == 0 {
        return Err(PlanError::NoConcurrency);
    }
    let usable = usable_frequencies(phy);
    let best = |wanted: &[u32]| wanted.iter().copied().find(|f| usable.contains(f));
    let (best5, best2) = (best(&PREFERRED_5GHZ), best(&PREFERRED_2GHZ));
    let candidates = match station_frequency(station) {
        None => [best5, best2],
        Some(f) => {
            let same = usable.contains(&f).then_some(f);
            let other = |band: Option<u32>| band.filter(|_| channels >= 2);
            if f >= 5000 { [same, other(best2)] } else { [other(best5), same] }
        }
    };
    let list: Vec<u32> = candidates.into_iter().flatten().collect();
    if list.is_empty() { Err(PlanError::NoChannel) } else { Ok(list) }
}

fn station_frequency(link: &str) -> Option<u32> {
    link.lines().find_map(|l| l.trim().strip_prefix("freq:")).and_then(mhz)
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

    const DUAL_BAND: &str = "\tvalid interface combinations:\n\t\t * #{ managed } <= 2, #{ AP } <= 2,\n\t\t   total <= 4, #channels <= 2\n\tHT Capability overrides:\n";
    const CHANNELS: &str = "\t\tFrequencies:\n\t\t\t* 2412 MHz [1] (20.0 dBm)\n\t\t\t* 2437 MHz [6] (20.0 dBm)\n\t\t\t* 5180 MHz [36] (20.0 dBm)\n\t\t\t* 5260 MHz [52] (20.0 dBm) (radar detection)\n\t\t\t* 5745.0 MHz [149] (30.0 dBm)\n";

    #[test]
    fn plans_5ghz_first_and_respects_station_channel() {
        let phy = format!("Wiphy phy0\n{CHANNELS}{DUAL_BAND}");
        assert_eq!(plan("Not connected.\n", &phy).unwrap(), [5745, 2437]);
        assert_eq!(plan("Connected\n\tfreq: 5180.0\n", &phy).unwrap(), [5180, 2437]);
        assert_eq!(plan("Connected\n\tfreq: 5260\n", &phy).unwrap(), [2437]);
    }
}
