//! Strictly Read-Only TeslaCam / Sentry Mode Event Indexer & RFC-9110 Byte-Range Streamer.
//!
//! Scans `/mnt/usb/TeslaCam`, `/media/TeslaCam`, `/run/media/TeslaCam`, or `EVUIOS_TESLACAM_DIR`
//! for `{SentryClips,SavedClips,RecentClips}/<event_dir>/event.json`, `thumb.png`, and multi-minute
//! 4-camera `.mp4` segments.
//! Never opens any USB file with write permissions (`O_RDONLY` only) so Tesla's native dashcam
//! recorder never suffers filesystem contention or corruption.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SentryCameraClips {
    pub front: Option<String>,
    pub back: Option<String>,
    pub left_repeater: Option<String>,
    pub right_repeater: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SentrySegment {
    pub label: String,
    pub prefix: String,
    pub is_trigger_segment: bool,
    pub clips: SentryCameraClips,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SentryEventSummary {
    pub event_id: String,
    pub folder_kind: String, // "SentryClips" | "SavedClips"
    pub timestamp: String,
    pub city: String,
    pub street: String,
    pub reason: String,
    pub trigger_camera: String,
    pub trigger_camera_slot: String, // "front" | "back" | "left_repeater" | "right_repeater"
    pub trigger_segment_index: usize,
    pub trigger_offset_sec: u32,
    pub thumb_rel: Option<String>,
    pub est_lat: String,
    pub est_lon: String,
    pub clips: SentryCameraClips,
    pub segments: Vec<SentrySegment>,
}

#[derive(Deserialize, Default)]
struct RawTeslaEventJson {
    #[serde(default)]
    timestamp: String,
    #[serde(default)]
    city: String,
    #[serde(default)]
    street: String,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    camera: String,
    #[serde(default)]
    est_lat: String,
    #[serde(default)]
    est_lon: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum MediaRangePlan {
    Full {
        path: PathBuf,
        total_len: u64,
    },
    Partial {
        path: PathBuf,
        start: u64,
        end: u64,
        total_len: u64,
    },
    Unsatisfiable {
        total_len: u64,
    },
}

pub fn locate_teslacam_root() -> Option<PathBuf> {
    if let Ok(custom) = std::env::var("EVUIOS_TESLACAM_DIR") {
        let p = PathBuf::from(custom);
        if p.is_dir() {
            return Some(p);
        }
    }
    let defaults = [
        "/mnt/usb/TeslaCam",
        "/mnt/media/TeslaCam",
        "/media/TeslaCam",
        "/run/media/TeslaCam",
    ];
    for d in defaults {
        let p = Path::new(d);
        if p.is_dir() {
            return Some(p.to_path_buf());
        }
    }
    for parent in ["/mnt/usb", "/media", "/run/media"] {
        if let Ok(entries) = fs::read_dir(parent) {
            for e in entries.flatten() {
                let candidate = e.path().join("TeslaCam");
                if candidate.is_dir() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn map_tesla_camera_id_to_slot(cam: &str) -> &'static str {
    match cam.trim() {
        "5" | "3" => "left_repeater",
        "6" | "4" => "right_repeater",
        "7" | "8" => "back",
        _ => "front",
    }
}

/// Parse `YYYY-MM-DD_HH-MM-SS` or ISO `YYYY-MM-DDTHH:MM:SS` into `(YYYY, MM, DD, hh, mm, ss)` seconds-of-day
/// so we can match `event.json`'s `timestamp` against segment filenames accurately without external chrono crates.
fn parse_ymdhms_key(s: &str) -> Option<(u32, u32, u32, u32)> {
    // Normalize separators (`T`, `_`, `-`, `:`) into digits chunks
    let nums: Vec<u32> = s
        .split(|c: char| !c.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .take(6)
        .filter_map(|p| p.parse::<u32>().ok())
        .collect();
    if nums.len() < 6 {
        return None;
    }
    let day_sec = nums[3] * 3600 + nums[4] * 60 + nums[5];
    Some((nums[0], nums[1], nums[2], day_sec))
}

/// Index up to `limit` most recent Sentry & Saved clip events strictly read-only.
pub fn list_teslacam_events(root: &Path, limit: usize) -> Vec<SentryEventSummary> {
    let mut events = Vec::new();
    for kind in ["SentryClips", "SavedClips"] {
        let dir = root.join(kind);
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut folders: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        folders.sort();
        folders.reverse();

        for folder in folders {
            if events.len() >= limit {
                break;
            }
            let folder_name = folder
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("event")
                .to_owned();
            let meta: RawTeslaEventJson = fs::read(folder.join("event.json"))
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_default();

            let thumb_rel = if folder.join("thumb.png").is_file() {
                Some(format!("{kind}/{folder_name}/thumb.png"))
            } else {
                None
            };

            // Group all 1-minute `.mp4` files by timestamp prefix (`2026-12-18_22-10-13`)
            let mut by_prefix: BTreeMap<String, SentryCameraClips> = BTreeMap::new();
            if let Ok(files) = fs::read_dir(&folder) {
                for entry in files.flatten() {
                    let Ok(name) = entry.file_name().into_string() else {
                        continue;
                    };
                    if !name.ends_with(".mp4") {
                        continue;
                    }
                    // Guard against zero-byte corrupt tail files
                    if entry.metadata().map(|m| m.len()).unwrap_or(0) < 1024 {
                        continue;
                    }
                    let rel = format!("{kind}/{folder_name}/{name}");
                    if let Some(pref) = name.strip_suffix("-front.mp4") {
                        by_prefix.entry(pref.to_owned()).or_default().front = Some(rel);
                    } else if let Some(pref) = name.strip_suffix("-back.mp4") {
                        by_prefix.entry(pref.to_owned()).or_default().back = Some(rel);
                    } else if let Some(pref) = name.strip_suffix("-left_repeater.mp4") {
                        by_prefix.entry(pref.to_owned()).or_default().left_repeater = Some(rel);
                    } else if let Some(pref) = name.strip_suffix("-right_repeater.mp4") {
                        by_prefix.entry(pref.to_owned()).or_default().right_repeater = Some(rel);
                    }
                }
            }

            if by_prefix.is_empty() {
                continue;
            }

            let prefixes: Vec<String> = by_prefix.keys().cloned().collect();
            let trigger_key = parse_ymdhms_key(&meta.timestamp);
            let mut trigger_idx = prefixes.len().saturating_sub(1);
            let mut trigger_offset_sec = 0u32;

            if let Some((ty, tm, td, tsec)) = trigger_key {
                for (idx, pref) in prefixes.iter().enumerate() {
                    if let Some((sy, sm, sd, ssec)) = parse_ymdhms_key(pref)
                        && (sy, sm, sd) == (ty, tm, td)
                        && ssec <= tsec
                    {
                        trigger_idx = idx;
                        trigger_offset_sec = (tsec - ssec).min(58);
                    }
                }
            }

            let mut segments = Vec::with_capacity(by_prefix.len());
            for (idx, (pref, clips)) in by_prefix.into_iter().enumerate() {
                // Format `2026-12-18_22-10-13` -> `22:10:13`
                let label = pref
                    .split('_')
                    .nth(1)
                    .map(|hms| hms.replace('-', ":"))
                    .unwrap_or_else(|| pref.clone());
                segments.push(SentrySegment {
                    label,
                    prefix: pref,
                    is_trigger_segment: idx == trigger_idx,
                    clips,
                });
            }

            let default_clips = segments[trigger_idx].clips.clone();
            let trigger_cam = if meta.camera.is_empty() {
                "0".into()
            } else {
                meta.camera
            };
            let trigger_slot = map_tesla_camera_id_to_slot(&trigger_cam).to_owned();

            events.push(SentryEventSummary {
                event_id: format!("{kind}:{folder_name}"),
                folder_kind: kind.to_owned(),
                timestamp: if meta.timestamp.is_empty() {
                    folder_name
                } else {
                    meta.timestamp
                },
                city: if meta.city.is_empty() {
                    "未知位置".into()
                } else {
                    meta.city
                },
                street: meta.street,
                reason: if meta.reason.is_empty() {
                    "sentry_aware_object_detection".into()
                } else {
                    meta.reason
                },
                trigger_camera: trigger_cam,
                trigger_camera_slot: trigger_slot,
                trigger_segment_index: trigger_idx,
                trigger_offset_sec,
                thumb_rel,
                est_lat: meta.est_lat,
                est_lon: meta.est_lon,
                clips: default_clips,
                segments,
            });
        }
    }
    events
}

fn validate_safe_rel_media_path(root: &Path, rel: &str, expected_ext: &str) -> Result<PathBuf, &'static str> {
    if !rel.ends_with(expected_ext) {
        return Err("unsupported file extension");
    }
    let rel_path = Path::new(rel);
    if rel_path.is_absolute()
        || rel_path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err("path traversal blocked");
    }
    let full = root.join(rel_path);
    if !full.is_file() {
        return Err("media file not found");
    }
    Ok(full)
}

pub fn read_teslacam_thumb_png(root: &Path, rel_thumb: &str) -> Result<Vec<u8>, &'static str> {
    let full = validate_safe_rel_media_path(root, rel_thumb, ".png")?;
    let meta = fs::metadata(&full).map_err(|_| "stat failed")?;
    if meta.len() > 4 * 1024 * 1024 {
        return Err("thumbnail too large");
    }
    fs::read(&full).map_err(|_| "read failed")
}

/// Parse an RFC-9110 `Range: bytes=...` header against a validated read-only `.mp4` file
/// without artificial 2 MiB truncation, supporting `bytes=start-`, `bytes=start-end`, and `bytes=-suffix`.
pub fn plan_teslacam_mp4_range(
    root: &Path,
    rel_clip: &str,
    range_header: Option<&str>,
) -> Result<MediaRangePlan, &'static str> {
    let full = validate_safe_rel_media_path(root, rel_clip, ".mp4")?;
    let total_len = fs::metadata(&full).map_err(|_| "stat failed")?.len();
    if total_len == 0 {
        return Err("empty mp4 clip");
    }

    let Some(raw_hdr) = range_header.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(MediaRangePlan::Full {
            path: full,
            total_len,
        });
    };

    let Some(spec) = raw_hdr.strip_prefix("bytes=") else {
        return Ok(MediaRangePlan::Full {
            path: full,
            total_len,
        });
    };
    // Handle first range if multi-range header is sent
    let first_range = spec.split(',').next().unwrap_or(spec).trim();
    let Some((s_str, e_str)) = first_range.split_once('-') else {
        return Ok(MediaRangePlan::Full {
            path: full,
            total_len,
        });
    };

    let s_trim = s_str.trim();
    let e_trim = e_str.trim();

    if s_trim.is_empty() {
        // Suffix range: `bytes=-65536` (WebKit/Safari tail `moov` probe!)
        let Ok(suffix_len) = e_trim.parse::<u64>() else {
            return Ok(MediaRangePlan::Unsatisfiable { total_len });
        };
        if suffix_len == 0 {
            return Ok(MediaRangePlan::Unsatisfiable { total_len });
        }
        let take = suffix_len.min(total_len);
        let start = total_len - take;
        return Ok(MediaRangePlan::Partial {
            path: full,
            start,
            end: total_len - 1,
            total_len,
        });
    }

    let Ok(start) = s_trim.parse::<u64>() else {
        return Ok(MediaRangePlan::Unsatisfiable { total_len });
    };
    if start >= total_len {
        return Ok(MediaRangePlan::Unsatisfiable { total_len });
    }

    let end = if e_trim.is_empty() {
        // Open-ended range `bytes=0-` or `bytes=16515072-`: MUST return `total_len - 1` per RFC 9110!
        total_len - 1
    } else {
        let Ok(parsed_end) = e_trim.parse::<u64>() else {
            return Ok(MediaRangePlan::Unsatisfiable { total_len });
        };
        if parsed_end < start {
            return Ok(MediaRangePlan::Unsatisfiable { total_len });
        }
        parsed_end.min(total_len - 1)
    };

    Ok(MediaRangePlan::Partial {
        path: full,
        start,
        end,
        total_len,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc9110_range_planner_handles_open_bounded_and_suffix_ranges() {
        let tmp = std::env::temp_dir().join(format!("evuios_sentry_test_{}", std::process::id()));
        let clip_dir = tmp.join("SentryClips/2026-12-18_22-11-54");
        fs::create_dir_all(&clip_dir).unwrap();
        let mp4_path = clip_dir.join("2026-12-18_22-10-13-front.mp4");
        fs::write(&mp4_path, vec![0x42u8; 5_000_000]).unwrap();
        fs::write(
            clip_dir.join("event.json"),
            r#"{"timestamp":"2026-12-18T22:10:52","city":"上海","reason":"sentry_aware_object_detection","camera":"6"}"#,
        )
        .unwrap();

        let rel = "SentryClips/2026-12-18_22-11-54/2026-12-18_22-10-13-front.mp4";
        // 1. No Range -> Full 5,000,000 bytes (NOT truncated to 2 MiB!)
        assert_eq!(
            plan_teslacam_mp4_range(&tmp, rel, None).unwrap(),
            MediaRangePlan::Full {
                path: mp4_path.clone(),
                total_len: 5_000_000
            }
        );
        // 2. Open-ended `bytes=0-` -> Partial 0..=4,999,999 (NOT truncated to 2 MiB!)
        assert_eq!(
            plan_teslacam_mp4_range(&tmp, rel, Some("bytes=0-")).unwrap(),
            MediaRangePlan::Partial {
                path: mp4_path.clone(),
                start: 0,
                end: 4_999_999,
                total_len: 5_000_000
            }
        );
        // 3. Safari/WebKit tail `moov` probe `bytes=-65536`
        assert_eq!(
            plan_teslacam_mp4_range(&tmp, rel, Some("bytes=-65536")).unwrap(),
            MediaRangePlan::Partial {
                path: mp4_path.clone(),
                start: 5_000_000 - 65_536,
                end: 4_999_999,
                total_len: 5_000_000
            }
        );
        // 4. Out-of-bounds -> 416 Unsatisfiable
        assert_eq!(
            plan_teslacam_mp4_range(&tmp, rel, Some("bytes=5000000-")).unwrap(),
            MediaRangePlan::Unsatisfiable { total_len: 5_000_000 }
        );

        // 5. Trigger segment & offset calculation (`22:10:52` - `22:10:13` = `39s`, camera `6` -> `right_repeater`)
        let events = list_teslacam_events(&tmp, 10);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].trigger_camera_slot, "right_repeater");
        assert_eq!(events[0].trigger_offset_sec, 39);

        let _ = fs::remove_dir_all(&tmp);
    }
}
