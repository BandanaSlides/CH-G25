use crate::error::{AirDeckError, Result};
use crate::model::{format_timecode, BreakPolicy, Segment};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const FALLBACK_COMMERCIAL_DURATION_SECS: f64 = 30.0;

/// Where playback should return after a commercial break pod finishes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ReturnTarget {
    /// Resume an interrupted program segment at the exact saved timestamp.
    ResumeSegment {
        segment_id: Uuid,
        position_secs: f64,
    },
    /// Advance cleanly to the next segment in the rundown (boundary break).
    AdvanceToNextSegment,
}

/// Active multi-clip commercial pod currently airing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActivePod {
    pub clips: Vec<Segment>,
    pub current_index: usize,
    pub clip_elapsed_secs: f64,
    pub completed_clips_duration_secs: f64,
    pub total_duration_secs: f64,
    pub return_target: ReturnTarget,
}

impl ActivePod {
    pub fn current_clip(&self) -> Option<&Segment> {
        self.clips.get(self.current_index)
    }

    pub fn next_clip(&self) -> Option<&Segment> {
        self.clips.get(self.current_index + 1)
    }

    pub fn elapsed_secs(&self) -> f64 {
        (self.completed_clips_duration_secs + self.clip_elapsed_secs).min(self.total_duration_secs)
    }

    pub fn remaining_secs(&self) -> f64 {
        (self.total_duration_secs - self.elapsed_secs()).max(0.0)
    }
}

/// Lifecycle state of the commercial break state machine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum BreakState {
    OnAir {
        program_elapsed_since_break: f64,
    },
    /// A scheduled break is due and queued for the next segment boundary.
    BreakPending {
        program_elapsed_since_break: f64,
    },
    InBreak(ActivePod),
}

impl Default for BreakState {
    fn default() -> Self {
        Self::OnAir {
            program_elapsed_since_break: 0.0,
        }
    }
}

/// Result of advancing a clip inside an active commercial pod.
#[derive(Debug, Clone)]
pub enum PodAdvanceResult {
    /// Continue airing the next commercial/interlude clip in the pod.
    NextClip(Segment),
    /// Pod complete — smoothly return to the active program.
    ReturnToProgram(ReturnTarget),
}

/// Read-only UI/TUI snapshot of commercial break status and countdown.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct BreakStatusSnapshot {
    pub in_break: bool,
    pub break_pending: bool,
    pub clip_index: usize,
    pub clip_count: usize,
    pub remaining_secs: f64,
    pub total_secs: f64,
    pub formatted_countdown: String,
    pub current_clip_title: Option<String>,
    pub next_scheduled_in_secs: Option<f64>,
}

/// Pure-Rust commercial break and multi-clip pod state machine.
#[derive(Debug, Clone, Default)]
pub struct CommercialPodMachine {
    state: BreakState,
    rotation_cursor: usize,
}

impl CommercialPodMachine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn state(&self) -> &BreakState {
        &self.state
    }

    pub fn is_in_break(&self) -> bool {
        matches!(self.state, BreakState::InBreak(_))
    }

    pub fn is_break_pending(&self) -> bool {
        matches!(self.state, BreakState::BreakPending { .. })
    }

    pub fn active_pod(&self) -> Option<&ActivePod> {
        match &self.state {
            BreakState::InBreak(pod) => Some(pod),
            _ => None,
        }
    }

    /// Record program playback elapsed time. Returns `true` if a scheduled break should fire
    /// immediately (when `wait_for_segment_boundary` is false).
    pub fn record_program_progress(&mut self, delta_secs: f64, policy: &BreakPolicy) -> bool {
        if delta_secs <= 0.0 || !policy.auto_breaks_enabled || policy.interval_secs <= 0.0 {
            return false;
        }
        match &mut self.state {
            BreakState::OnAir {
                program_elapsed_since_break,
            } => {
                *program_elapsed_since_break += delta_secs;
                if *program_elapsed_since_break >= policy.interval_secs {
                    if policy.wait_for_segment_boundary {
                        let elapsed = *program_elapsed_since_break;
                        self.state = BreakState::BreakPending {
                            program_elapsed_since_break: elapsed,
                        };
                        return false;
                    } else {
                        return true;
                    }
                }
                false
            }
            BreakState::BreakPending {
                program_elapsed_since_break,
            } => {
                *program_elapsed_since_break += delta_secs;
                false
            }
            BreakState::InBreak(_) => false,
        }
    }

    /// Check whether a scheduled break should fire right now at a program segment boundary.
    pub fn should_fire_at_boundary(&self, policy: &BreakPolicy) -> bool {
        if !policy.auto_breaks_enabled {
            return false;
        }
        match &self.state {
            BreakState::BreakPending { .. } => true,
            BreakState::OnAir {
                program_elapsed_since_break,
            } => policy.interval_secs > 0.0 && *program_elapsed_since_break >= policy.interval_secs,
            BreakState::InBreak(_) => false,
        }
    }

    /// Assemble a multi-clip commercial pod respecting `max_pod_duration_secs` (e.g. <= 01:30 / 90s)
    /// while rotating smoothly through the commercial/interlude pool.
    pub fn build_pod(
        &mut self,
        pool: &[Segment],
        policy: &BreakPolicy,
        max_duration_override: Option<f64>,
    ) -> Result<Vec<Segment>> {
        let playable: Vec<&Segment> = pool.iter().filter(|s| s.is_playable()).collect();
        if playable.is_empty() {
            return Err(AirDeckError::NoCommercialClips);
        }

        let max_budget = max_duration_override
            .unwrap_or(policy.max_pod_duration_secs)
            .max(5.0);
        let max_clips = policy.max_clips_per_pod.max(1).min(playable.len());

        let mut selected: Vec<Segment> = Vec::new();
        let mut accumulated = 0.0;
        let len = playable.len();
        let start = self.rotation_cursor % len;

        for offset in 0..len {
            if selected.len() >= max_clips {
                break;
            }
            let idx = (start + offset) % len;
            let clip = playable[idx];
            let dur = clip
                .duration_secs
                .filter(|d| d.is_finite() && *d > 0.0)
                .unwrap_or(FALLBACK_COMMERCIAL_DURATION_SECS);

            if selected.is_empty() || accumulated + dur <= max_budget + 0.01 {
                selected.push(clip.clone());
                accumulated += dur;
            }
        }

        // Advance rotation cursor past the clips we picked so the next pod feels fresh.
        self.rotation_cursor = (start + selected.len().max(1)) % len;
        Ok(selected)
    }

    /// Enter a commercial break pod immediately (either on-demand or scheduled).
    pub fn start_break_pod(
        &mut self,
        pool: &[Segment],
        policy: &BreakPolicy,
        return_target: ReturnTarget,
        max_duration_override: Option<f64>,
    ) -> Result<Segment> {
        let clips = self.build_pod(pool, policy, max_duration_override)?;
        let total_duration_secs: f64 = clips
            .iter()
            .map(|c| {
                c.duration_secs
                    .filter(|d| d.is_finite() && *d > 0.0)
                    .unwrap_or(FALLBACK_COMMERCIAL_DURATION_SECS)
            })
            .sum();
        let first_clip = clips[0].clone();
        self.state = BreakState::InBreak(ActivePod {
            clips,
            current_index: 0,
            clip_elapsed_secs: 0.0,
            completed_clips_duration_secs: 0.0,
            total_duration_secs,
            return_target,
        });
        Ok(first_clip)
    }

    /// Update active clip timecode and refine total pod duration when libmpv reports exact duration.
    pub fn update_clip_progress(&mut self, time_pos: f64, actual_duration: Option<f64>) {
        if let BreakState::InBreak(pod) = &mut self.state {
            if let Some(dur) = actual_duration.filter(|d| d.is_finite() && *d > 0.0) {
                if let Some(clip) = pod.clips.get_mut(pod.current_index) {
                    let old = clip
                        .duration_secs
                        .filter(|d| d.is_finite() && *d > 0.0)
                        .unwrap_or(FALLBACK_COMMERCIAL_DURATION_SECS);
                    if (old - dur).abs() > 0.25 {
                        clip.duration_secs = Some(dur);
                        pod.total_duration_secs = (pod.total_duration_secs - old + dur).max(1.0);
                    }
                }
            }
            if time_pos.is_finite() && time_pos >= 0.0 {
                pod.clip_elapsed_secs = time_pos;
            }
        }
    }

    /// Called when the current commercial clip finishes playback (EOF).
    pub fn advance_pod_clip(&mut self) -> Option<PodAdvanceResult> {
        let BreakState::InBreak(pod) = &mut self.state else {
            return None;
        };
        let finished_dur = pod
            .current_clip()
            .and_then(|c| c.duration_secs)
            .filter(|d| d.is_finite() && *d > 0.0)
            .unwrap_or_else(|| pod.clip_elapsed_secs.max(FALLBACK_COMMERCIAL_DURATION_SECS));

        pod.completed_clips_duration_secs += finished_dur;
        pod.clip_elapsed_secs = 0.0;
        pod.current_index += 1;

        if let Some(next_clip) = pod.current_clip().cloned() {
            Some(PodAdvanceResult::NextClip(next_clip))
        } else {
            let return_target = pod.return_target.clone();
            self.state = BreakState::OnAir {
                program_elapsed_since_break: 0.0,
            };
            Some(PodAdvanceResult::ReturnToProgram(return_target))
        }
    }

    /// Cut back from break to air immediately.
    pub fn cancel_break(&mut self) -> Option<ReturnTarget> {
        match std::mem::take(&mut self.state) {
            BreakState::InBreak(pod) => {
                self.state = BreakState::OnAir {
                    program_elapsed_since_break: 0.0,
                };
                Some(pod.return_target)
            }
            other => {
                self.state = other;
                None
            }
        }
    }

    pub fn snapshot(&self, policy: &BreakPolicy) -> BreakStatusSnapshot {
        match &self.state {
            BreakState::InBreak(pod) => {
                let rem = pod.remaining_secs();
                BreakStatusSnapshot {
                    in_break: true,
                    break_pending: false,
                    clip_index: pod.current_index + 1,
                    clip_count: pod.clips.len(),
                    remaining_secs: rem,
                    total_secs: pod.total_duration_secs,
                    formatted_countdown: format_timecode(rem),
                    current_clip_title: pod.current_clip().map(|c| c.title.clone()),
                    next_scheduled_in_secs: None,
                }
            }
            BreakState::BreakPending { .. } => BreakStatusSnapshot {
                in_break: false,
                break_pending: true,
                formatted_countdown: "NEXT".to_string(),
                next_scheduled_in_secs: Some(0.0),
                ..Default::default()
            },
            BreakState::OnAir {
                program_elapsed_since_break,
            } => {
                let next_in = if policy.auto_breaks_enabled && policy.interval_secs > 0.0 {
                    Some((policy.interval_secs - *program_elapsed_since_break).max(0.0))
                } else {
                    None
                };
                BreakStatusSnapshot {
                    in_break: false,
                    break_pending: false,
                    next_scheduled_in_secs: next_in,
                    formatted_countdown: next_in
                        .map(format_timecode)
                        .unwrap_or_else(|| "--:--".to_string()),
                    ..Default::default()
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::SegmentKind;

    fn ad_clip(title: &str, dur: f64) -> Segment {
        let mut s = Segment::new_stream(
            format!("https://example.com/{title}.mp4"),
            Some(title.to_string()),
            SegmentKind::Commercial,
        );
        s.duration_secs = Some(dur);
        s
    }

    #[test]
    fn builds_pod_within_90s_budget_and_rotates() {
        let pool = vec![
            ad_clip("Spot 1", 30.0),
            ad_clip("Spot 2", 30.0),
            ad_clip("Spot 3", 30.0),
            ad_clip("Spot 4", 45.0),
        ];
        let policy = BreakPolicy {
            max_pod_duration_secs: 90.0,
            ..Default::default()
        };
        let mut sm = CommercialPodMachine::new();
        let pod1 = sm.build_pod(&pool, &policy, None).unwrap();
        assert_eq!(pod1.len(), 3);
        let dur1: f64 = pod1.iter().filter_map(|c| c.duration_secs).sum();
        assert!(dur1 <= 90.0);

        // Second pod starts at Spot 4
        let pod2 = sm.build_pod(&pool, &policy, None).unwrap();
        assert_eq!(pod2[0].title, "Spot 4");
        let dur2: f64 = pod2.iter().filter_map(|c| c.duration_secs).sum();
        assert!(dur2 <= 90.0);
    }

    #[test]
    fn pod_lifecycle_returns_to_program() {
        let pool = vec![ad_clip("Spot A", 15.0), ad_clip("Spot B", 15.0)];
        let policy = BreakPolicy::default();
        let mut sm = CommercialPodMachine::new();
        let prog_id = Uuid::new_v4();

        let first = sm
            .start_break_pod(
                &pool,
                &policy,
                ReturnTarget::ResumeSegment {
                    segment_id: prog_id,
                    position_secs: 123.4,
                },
                None,
            )
            .unwrap();
        assert_eq!(first.title, "Spot A");
        assert!(sm.is_in_break());

        match sm.advance_pod_clip().unwrap() {
            PodAdvanceResult::NextClip(c) => assert_eq!(c.title, "Spot B"),
            _ => panic!("expected next clip"),
        }

        match sm.advance_pod_clip().unwrap() {
            PodAdvanceResult::ReturnToProgram(ReturnTarget::ResumeSegment {
                segment_id,
                position_secs,
            }) => {
                assert_eq!(segment_id, prog_id);
                assert!((position_secs - 123.4).abs() < 0.001);
            }
            _ => panic!("expected return to program"),
        }
        assert!(!sm.is_in_break());
    }
}
