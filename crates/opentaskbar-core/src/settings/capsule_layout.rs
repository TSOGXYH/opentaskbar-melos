//! Multi-capsule free-position taskbar layout model, Melos host settings, and
//! deterministic collision-free track solver.
//!
//! All persisted fields live in [`DockSettings::extra`] so legacy JSON files
//! and the base settings schema remain 100% compatible without migration breakage.

use super::DockSettings;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const MELOS_EDITION_INIT_KEY: &str = "MelosEditionInitialized";
pub const MELOS_HOST_ENABLED_KEY: &str = "MelosHostEnabled";
pub const MELOS_AUTO_LAUNCH_KEY: &str = "MelosAutoLaunch";
pub const MELOS_CAPSULE_WIDTH_KEY: &str = "MelosCapsuleWidthDips";
pub const MELOS_EXE_PATH_KEY: &str = "MelosExecutablePath";

pub const CAPSULE_GAP_DIPS_KEY: &str = "CapsuleGapDips";
pub const SPLIT_EACH_WIDGET_CAPSULE_KEY: &str = "SplitEachWidgetCapsule";
pub const CAPSULE_SEGMENTS_KEY: &str = "CapsuleSegments";

pub const DEFAULT_MELOS_CAPSULE_WIDTH_DIPS: u16 = 248;
pub const MIN_MELOS_CAPSULE_WIDTH_DIPS: u16 = 140;
pub const MAX_MELOS_CAPSULE_WIDTH_DIPS: u16 = 520;

pub const DEFAULT_CAPSULE_GAP_DIPS: u16 = 10;
pub const MIN_CAPSULE_GAP_DIPS: u16 = 2;
pub const MAX_CAPSULE_GAP_DIPS: u16 = 64;

const fn default_free_ratio() -> f32 {
    0.5
}

/// Horizontal (or vertical-edge) anchor rule for one independent floating capsule.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CapsuleAnchor {
    Left,
    #[default]
    Center,
    Right,
    Free,
    /// Unrecognized value written by another build; behaves as `Center`.
    #[serde(other)]
    Unknown,
}

impl CapsuleAnchor {
    #[must_use]
    pub const fn resolved(self) -> Self {
        match self {
            Self::Unknown => Self::Center,
            other => other,
        }
    }
}

/// Persisted placement descriptor for a single independent floating capsule.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CapsuleSegmentSpec {
    pub id: String,
    /// Ordered member tokens placed inside this capsule:
    /// `"shell"`, `"melos"`, `"apps"`, `"widgets"`, `"tray"`, or `"widget:<id>"`.
    pub members: Vec<String>,
    #[serde(default)]
    pub anchor: CapsuleAnchor,
    /// Normalized track position (`0.0` = start edge, `1.0` = end edge) used when
    /// `anchor == CapsuleAnchor::Free`.
    #[serde(default = "default_free_ratio")]
    pub offset_ratio: f32,
}

/// Input item for [`solve_capsule_track`].
#[derive(Clone, Debug, PartialEq)]
pub struct CapsuleTrackItem {
    pub id: String,
    pub width_dips: f32,
    pub anchor: CapsuleAnchor,
    pub offset_ratio: f32,
}

/// Collision-free resolved interval along a taskbar edge track (DIPs).
#[derive(Clone, Debug, PartialEq)]
pub struct SolvedCapsule {
    pub id: String,
    pub start_dips: f32,
    pub end_dips: f32,
    pub anchor: CapsuleAnchor,
}

impl SolvedCapsule {
    #[must_use]
    pub fn width_dips(&self) -> f32 {
        (self.end_dips - self.start_dips).max(0.0)
    }
}

/// Deterministically places arbitrary mixtures of `Left`, `Center`, `Right`, and
/// `Free` capsules inside `[track_start, track_end]` with at least `gap` separation
/// and zero overlap.
#[must_use]
pub fn solve_capsule_track(
    track_start: f32,
    track_end: f32,
    gap: f32,
    items: &[CapsuleTrackItem],
) -> Vec<SolvedCapsule> {
    if items.is_empty() {
        return Vec::new();
    }
    let min_x = track_start.min(track_end);
    let max_x = track_start.max(track_end);
    let span = (max_x - min_x).max(0.0);
    let gap = if gap.is_finite() { gap.max(0.0) } else { 0.0 };

    // First compute desired start coordinates per anchor group.
    let mut desired: Vec<(usize, f32, f32, CapsuleAnchor)> = Vec::with_capacity(items.len());
    let mut left_cursor = min_x;
    let mut right_cursor = max_x;

    let total_center_w: f32 = items
        .iter()
        .filter(|item| item.anchor.resolved() == CapsuleAnchor::Center)
        .map(|item| item.width_dips.max(0.0))
        .sum();
    let center_count = items
        .iter()
        .filter(|item| item.anchor.resolved() == CapsuleAnchor::Center)
        .count();
    let center_group_w = total_center_w + gap * center_count.saturating_sub(1) as f32;
    let mut center_cursor = min_x + (span - center_group_w) * 0.5;

    for (idx, item) in items.iter().enumerate() {
        let width = if item.width_dips.is_finite() {
            item.width_dips.max(0.0)
        } else {
            0.0
        };
        let anchor = item.anchor.resolved();
        let start = match anchor {
            CapsuleAnchor::Left => {
                let s = left_cursor;
                left_cursor += width + gap;
                s
            }
            CapsuleAnchor::Center => {
                let s = center_cursor;
                center_cursor += width + gap;
                s
            }
            CapsuleAnchor::Free => {
                let ratio = if item.offset_ratio.is_finite() {
                    item.offset_ratio.clamp(0.0, 1.0)
                } else {
                    0.5
                };
                min_x + ratio * (span - width).max(0.0)
            }
            CapsuleAnchor::Right | CapsuleAnchor::Unknown => 0.0,
        };
        if anchor != CapsuleAnchor::Right {
            desired.push((idx, start, width, anchor));
        }
    }

    // Place Right-anchored capsules in order ending flush at max_x.
    let right_indices: Vec<usize> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.anchor.resolved() == CapsuleAnchor::Right)
        .map(|(idx, _)| idx)
        .collect();
    for &idx in right_indices.iter().rev() {
        let width = if items[idx].width_dips.is_finite() {
            items[idx].width_dips.max(0.0)
        } else {
            0.0
        };
        let start = right_cursor - width;
        right_cursor = start - gap;
        desired.push((idx, start, width, CapsuleAnchor::Right));
    }

    // Sort by desired center (stable by original index) and run two-pass sweep
    // to guarantee minimum gap and strict containment in [min_x, max_x].
    desired.sort_by(|a, b| {
        let ca = a.1 + a.2 * 0.5;
        let cb = b.1 + b.2 * 0.5;
        ca.total_cmp(&cb).then_with(|| a.0.cmp(&b.0))
    });

    let mut positions: Vec<f32> = desired.iter().map(|entry| entry.1).collect();
    // Forward push: enforce left bound and minimum spacing.
    for i in 0..desired.len() {
        let min_allowed = if i == 0 {
            min_x
        } else {
            positions[i - 1] + desired[i - 1].2 + gap
        };
        if positions[i] < min_allowed {
            positions[i] = min_allowed;
        }
    }
    // Backward pull: enforce right bound without introducing overlap.
    if let Some(last) = desired.len().checked_sub(1) {
        let max_last = (max_x - desired[last].2).max(min_x);
        if positions[last] > max_last {
            positions[last] = max_last;
        }
        for i in (0..last).rev() {
            let max_allowed = positions[i + 1] - gap - desired[i].2;
            if positions[i] > max_allowed {
                positions[i] = max_allowed;
            }
        }
        // Final clamp if total widths exceed available monitor width.
        if positions[0] < min_x {
            positions[0] = min_x;
            for i in 1..desired.len() {
                let min_next = positions[i - 1] + desired[i - 1].2 + gap;
                if positions[i] < min_next {
                    positions[i] = min_next.min((max_x - desired[i].2).max(min_x));
                }
            }
        }
    }

    let mut result: Vec<Option<SolvedCapsule>> = vec![None; items.len()];
    for (sorted_i, (orig_idx, _, width, anchor)) in desired.into_iter().enumerate() {
        let start = positions[sorted_i].max(min_x);
        let end = (start + width).min(max_x.max(start));
        result[orig_idx] = Some(SolvedCapsule {
            id: items[orig_idx].id.clone(),
            start_dips: start,
            end_dips: end,
            anchor,
        });
    }
    result.into_iter().flatten().collect()
}

fn read_extra_bool(settings: &DockSettings, key: &str, default: bool) -> bool {
    settings
        .extra
        .get(key)
        .and_then(|v| {
            v.as_bool().or_else(|| {
                v.as_str().and_then(|s| {
                    if s.eq_ignore_ascii_case("true") {
                        Some(true)
                    } else if s.eq_ignore_ascii_case("false") {
                        Some(false)
                    } else {
                        None
                    }
                })
            })
        })
        .unwrap_or(default)
}

impl DockSettings {
    /// Seeds unified OpenTaskbar+Melos edition defaults once for live app profiles
    /// without altering raw `DockSettings::default()` test fixtures.
    pub fn ensure_melos_edition_defaults(&mut self) -> bool {
        if self.extra.contains_key(MELOS_EDITION_INIT_KEY) {
            return false;
        }
        self.extra
            .insert(MELOS_EDITION_INIT_KEY.to_owned(), json!(true));
        self.set_melos_host_enabled(true);
        self.set_melos_auto_launch(true);
        self.set_split_each_widget_capsule(true);
        self.dock_shell_style = super::DockShellStyle::FreeCapsules;
        self.enabled_widgets
            .retain(|w| !w.eq_ignore_ascii_case("media"));
        self.check_updates = false;
        self.auto_update = false;
        true
    }

    /// Whether the native Melos music player host slot is enabled (and built-in
    /// SMTC/lyrics/artwork polling is parked for zero redundancy). Defaults to `false`
    /// on raw `DockSettings::default()` so upstream unit tests remain unchanged;
    /// live app startup calls [`Self::ensure_melos_edition_defaults`] to opt in.
    #[must_use]
    pub fn melos_host_enabled(&self) -> bool {
        read_extra_bool(self, MELOS_HOST_ENABLED_KEY, false)
    }

    pub fn set_melos_host_enabled(&mut self, enabled: bool) {
        self.extra
            .insert(MELOS_HOST_ENABLED_KEY.to_owned(), json!(enabled));
    }

    /// Whether OpenTaskbar automatically launches the bundled `Melos\AFMediaBar.exe`
    /// when `melos_host_enabled` is active and Melos is not already running.
    #[must_use]
    pub fn melos_auto_launch(&self) -> bool {
        read_extra_bool(self, MELOS_AUTO_LAUNCH_KEY, true)
    }

    pub fn set_melos_auto_launch(&mut self, enabled: bool) {
        self.extra
            .insert(MELOS_AUTO_LAUNCH_KEY.to_owned(), json!(enabled));
    }

    /// Base width (DIPs) reserved for the hosted Melos music capsule slot.
    #[must_use]
    pub fn melos_capsule_width_dips(&self) -> u16 {
        self.extra
            .get(MELOS_CAPSULE_WIDTH_KEY)
            .and_then(Value::as_u64)
            .map_or(DEFAULT_MELOS_CAPSULE_WIDTH_DIPS, |w| {
                w.clamp(
                    u64::from(MIN_MELOS_CAPSULE_WIDTH_DIPS),
                    u64::from(MAX_MELOS_CAPSULE_WIDTH_DIPS),
                ) as u16
            })
    }

    pub fn set_melos_capsule_width_dips(&mut self, width: u16) {
        let clamped = width.clamp(MIN_MELOS_CAPSULE_WIDTH_DIPS, MAX_MELOS_CAPSULE_WIDTH_DIPS);
        self.extra
            .insert(MELOS_CAPSULE_WIDTH_KEY.to_owned(), json!(clamped));
    }

    /// Optional explicit executable override for `AFMediaBar.exe`.
    #[must_use]
    pub fn melos_executable_path(&self) -> String {
        self.extra
            .get(MELOS_EXE_PATH_KEY)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned()
    }

    pub fn set_melos_executable_path(&mut self, path: &str) {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            self.extra.remove(MELOS_EXE_PATH_KEY);
        } else {
            self.extra
                .insert(MELOS_EXE_PATH_KEY.to_owned(), json!(trimmed));
        }
    }

    /// Minimum spacing (DIPs) between adjacent floating capsules in `FreeCapsules` mode.
    #[must_use]
    pub fn capsule_gap_dips(&self) -> f32 {
        self.extra
            .get(CAPSULE_GAP_DIPS_KEY)
            .and_then(Value::as_u64)
            .map_or(f32::from(DEFAULT_CAPSULE_GAP_DIPS), |gap| {
                gap.clamp(
                    u64::from(MIN_CAPSULE_GAP_DIPS),
                    u64::from(MAX_CAPSULE_GAP_DIPS),
                ) as f32
            })
    }

    pub fn set_capsule_gap_dips(&mut self, gap: u16) {
        let clamped = gap.clamp(MIN_CAPSULE_GAP_DIPS, MAX_CAPSULE_GAP_DIPS);
        self.extra
            .insert(CAPSULE_GAP_DIPS_KEY.to_owned(), json!(clamped));
    }

    /// When enabled (default), each active widget becomes its own floating capsule
    /// instead of bundling all widgets into one block.
    #[must_use]
    pub fn split_each_widget_capsule(&self) -> bool {
        read_extra_bool(self, SPLIT_EACH_WIDGET_CAPSULE_KEY, true)
    }

    pub fn set_split_each_widget_capsule(&mut self, split: bool) {
        self.extra
            .insert(SPLIT_EACH_WIDGET_CAPSULE_KEY.to_owned(), json!(split));
    }

    /// Raw persisted capsule segments (empty when using automatic defaults).
    #[must_use]
    pub fn capsule_segments(&self) -> Vec<CapsuleSegmentSpec> {
        self.extra
            .get(CAPSULE_SEGMENTS_KEY)
            .cloned()
            .and_then(|val| serde_json::from_value::<Vec<CapsuleSegmentSpec>>(val).ok())
            .unwrap_or_default()
    }

    pub fn set_capsule_segments(&mut self, segments: &[CapsuleSegmentSpec]) {
        if let Ok(val) = serde_json::to_value(segments) {
            self.extra.insert(CAPSULE_SEGMENTS_KEY.to_owned(), val);
        }
    }

    pub fn clear_capsule_segments(&mut self) {
        self.extra.remove(CAPSULE_SEGMENTS_KEY);
    }

    /// Updates or inserts a single capsule segment's anchor and normalized free ratio.
    pub fn update_capsule_position(
        &mut self,
        id: &str,
        members: &[String],
        anchor: CapsuleAnchor,
        offset_ratio: f32,
    ) {
        let ratio = if offset_ratio.is_finite() {
            offset_ratio.clamp(0.0, 1.0)
        } else {
            0.5
        };
        let mut segments = self.capsule_segments();
        if let Some(existing) = segments.iter_mut().find(|seg| seg.id == id) {
            existing.anchor = anchor.resolved();
            existing.offset_ratio = ratio;
            if existing.members.is_empty() {
                existing.members = members.to_vec();
            }
        } else {
            segments.push(CapsuleSegmentSpec {
                id: id.to_owned(),
                members: members.to_vec(),
                anchor: anchor.resolved(),
                offset_ratio: ratio,
            });
        }
        self.set_capsule_segments(&segments);
    }

    /// Reconciles persisted capsule placement preferences against the live enabled
    /// components so new widgets receive independent capsules automatically while
    /// preserving any user-dragged `Free` positions.
    #[must_use]
    pub fn effective_capsule_segments(
        &self,
        active_widget_ids: &[String],
        has_shell: bool,
        has_apps: bool,
        has_tray: bool,
    ) -> Vec<CapsuleSegmentSpec> {
        let saved = self.capsule_segments();
        let saved_for = |id: &str| saved.iter().find(|seg| seg.id == id);
        let resolve =
            |id: &str, members: Vec<String>, default_anchor: CapsuleAnchor, default_ratio: f32| {
                if let Some(existing) = saved_for(id) {
                    CapsuleSegmentSpec {
                        id: id.to_owned(),
                        members,
                        anchor: existing.anchor.resolved(),
                        offset_ratio: if existing.offset_ratio.is_finite() {
                            existing.offset_ratio.clamp(0.0, 1.0)
                        } else {
                            default_ratio
                        },
                    }
                } else {
                    CapsuleSegmentSpec {
                        id: id.to_owned(),
                        members,
                        anchor: default_anchor,
                        offset_ratio: default_ratio,
                    }
                }
            };

        let mut out = Vec::new();
        if has_shell {
            out.push(resolve(
                "shell",
                vec!["shell".to_owned()],
                CapsuleAnchor::Left,
                0.02,
            ));
        }
        if self.melos_host_enabled() {
            out.push(resolve(
                "melos",
                vec!["melos".to_owned()],
                CapsuleAnchor::Left,
                0.15,
            ));
        }
        if has_apps {
            out.push(resolve(
                "apps",
                vec!["apps".to_owned()],
                CapsuleAnchor::Center,
                0.5,
            ));
        }
        if self.split_each_widget_capsule() {
            let count = active_widget_ids.len().max(1) as f32;
            for (idx, wid) in active_widget_ids.iter().enumerate() {
                let id = format!("widget:{wid}");
                let fallback_ratio = (0.72 + (idx as f32 / count) * 0.16).clamp(0.0, 0.95);
                out.push(resolve(
                    &id,
                    vec![id.clone()],
                    CapsuleAnchor::Right,
                    fallback_ratio,
                ));
            }
        } else if !active_widget_ids.is_empty() {
            out.push(resolve(
                "widgets",
                active_widget_ids
                    .iter()
                    .map(|wid| format!("widget:{wid}"))
                    .collect(),
                CapsuleAnchor::Right,
                0.8,
            ));
        }
        if has_tray {
            out.push(resolve(
                "tray",
                vec!["tray".to_owned()],
                CapsuleAnchor::Right,
                0.98,
            ));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solve_capsule_track_keeps_anchors_and_prevents_overlap() {
        let items = vec![
            CapsuleTrackItem {
                id: "shell".into(),
                width_dips: 120.0,
                anchor: CapsuleAnchor::Left,
                offset_ratio: 0.0,
            },
            CapsuleTrackItem {
                id: "melos".into(),
                width_dips: 248.0,
                anchor: CapsuleAnchor::Left,
                offset_ratio: 0.1,
            },
            CapsuleTrackItem {
                id: "apps".into(),
                width_dips: 360.0,
                anchor: CapsuleAnchor::Center,
                offset_ratio: 0.5,
            },
            CapsuleTrackItem {
                id: "tray".into(),
                width_dips: 110.0,
                anchor: CapsuleAnchor::Right,
                offset_ratio: 1.0,
            },
        ];

        let solved = solve_capsule_track(8.0, 1912.0, 10.0, &items);
        assert_eq!(solved.len(), 4);
        assert!((solved[0].start_dips - 8.0).abs() < 0.01);
        assert!((solved[1].start_dips - 138.0).abs() < 0.01);
        assert!((solved[3].end_dips - 1912.0).abs() < 0.01);
        for pair in solved.windows(2) {
            assert!(
                pair[1].start_dips >= pair[0].end_dips + 9.99,
                "capsules overlapped: {pair:?}"
            );
        }
    }

    #[test]
    fn solve_capsule_track_resolves_free_collision_cleanly() {
        let items = vec![
            CapsuleTrackItem {
                id: "a".into(),
                width_dips: 200.0,
                anchor: CapsuleAnchor::Free,
                offset_ratio: 0.5,
            },
            CapsuleTrackItem {
                id: "b".into(),
                width_dips: 200.0,
                anchor: CapsuleAnchor::Free,
                offset_ratio: 0.5,
            },
        ];

        let solved = solve_capsule_track(0.0, 1000.0, 12.0, &items);
        assert_eq!(solved.len(), 2);
        assert!(solved[1].start_dips >= solved[0].end_dips + 11.99);
        assert!(solved[0].start_dips >= 0.0);
        assert!(solved[1].end_dips <= 1000.0);
    }

    #[test]
    fn melos_and_capsule_settings_round_trip_in_extra() {
        let mut settings = DockSettings::default();
        assert!(!settings.melos_host_enabled());
        assert!(settings.ensure_melos_edition_defaults());
        assert!(settings.melos_host_enabled());
        assert!(settings.melos_auto_launch());
        assert_eq!(
            settings.dock_shell_style,
            crate::settings::DockShellStyle::FreeCapsules
        );
        assert_eq!(settings.melos_capsule_width_dips(), 248);
        assert!(settings.split_each_widget_capsule());
        assert!((settings.capsule_gap_dips() - 10.0).abs() < 0.01);
        assert!(!settings.check_updates);
        assert!(!settings.auto_update);
        assert!(!settings.ensure_melos_edition_defaults());

        settings.set_melos_capsule_width_dips(999);
        assert_eq!(
            settings.melos_capsule_width_dips(),
            MAX_MELOS_CAPSULE_WIDTH_DIPS
        );
        settings.set_capsule_gap_dips(0);
        assert!((settings.capsule_gap_dips() - f32::from(MIN_CAPSULE_GAP_DIPS)).abs() < 0.01);

        settings.update_capsule_position("melos", &["melos".into()], CapsuleAnchor::Free, 0.22);
        let eff = settings.effective_capsule_segments(
            &["clock".into(), "stats".into()],
            true,
            true,
            true,
        );
        let melos = eff.iter().find(|s| s.id == "melos").expect("melos segment");
        assert_eq!(melos.anchor, CapsuleAnchor::Free);
        assert!((melos.offset_ratio - 0.22).abs() < 0.001);
        assert!(eff.iter().any(|s| s.id == "widget:clock"));
        assert!(eff.iter().any(|s| s.id == "widget:stats"));
    }
}
