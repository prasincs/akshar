//! Pure-Rust explicit state machine for Vim Normal-mode count prefixes and chords
//! (`5j`, `10k`, `3l`, `2h`, `12G`, `5gg`, `3n`, `15L`, `Escape` clears pending count).

/// Maximum numeric count prefix accepted (prevents overflow and huge accidental jumps).
pub const MAX_VIM_COUNT: usize = 999;

/// Explicit state of an in-progress Vim count / `g`-chord prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VimPrefixState {
    /// Accumulated positive numeric prefix (`1..=999`), if any.
    pub count: Option<usize>,
    /// Whether a leading `g` key is awaiting its second chord key (`gg`, `gl`, `gs`).
    pub pending_g: bool,
}

/// Result of feeding a Normal-mode key into [`VimPrefixState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VimPrefixStep {
    /// Digit or leading `g` was accumulated into the prefix; caller should prevent default and wait.
    Consumed,
    /// `Escape` cleared an active count/`g` prefix (do not cascade to closing search/panels).
    Cleared,
    /// `gg` completed with optional 1-based target count (`gg` -> first, `5gg` -> 5th item).
    GotoTopOrLine { count: Option<usize> },
    /// Pending `g` followed by a global chord key (`l`, `a`, `s`) — let `GlobalVimChords` handle it.
    DeferToGlobalChord,
    /// Regular command key ready for execution with its optional count prefix (consumed & reset).
    Execute { count: Option<usize> },
}

impl VimPrefixState {
    /// Returns `true` if a numeric count or `g` chord is currently pending.
    pub fn is_active(self) -> bool {
        self.count.is_some() || self.pending_g
    }

    /// Human-readable indicator for the Workbench/Dashboard Vim pill (e.g. `"5"`, `"10"`, `"5g"`, `"g"`).
    pub fn display_label(self) -> Option<String> {
        match (self.count, self.pending_g) {
            (Some(c), true) => Some(format!("{c}g")),
            (Some(c), false) => Some(c.to_string()),
            (None, true) => Some("g".to_string()),
            (None, false) => None,
        }
    }

    /// Reset prefix state to idle.
    pub fn clear(&mut self) {
        self.count = None;
        self.pending_g = false;
    }

    /// Feed a key name (`KeyboardEvent::key()`) and transition the prefix state cleanly.
    pub fn feed_key(&mut self, key: &str) -> VimPrefixStep {
        if key == "Escape" {
            if self.is_active() {
                self.clear();
                return VimPrefixStep::Cleared;
            }
            return VimPrefixStep::Execute { count: None };
        }

        // Ignore pure modifier keypresses so Shift (for `G`, `H`, `L`, `N`, `V`, `:`) never clears counts!
        if matches!(
            key,
            "Shift" | "Control" | "Alt" | "Meta" | "CapsLock" | "OS" | "AltGraph"
        ) {
            return VimPrefixStep::Consumed;
        }

        if self.pending_g {
            let count = self.count;
            self.clear();
            if key == "g" {
                return VimPrefixStep::GotoTopOrLine { count };
            }
            if matches!(key, "l" | "a" | "s") {
                return VimPrefixStep::DeferToGlobalChord;
            }
            return VimPrefixStep::Execute { count: None };
        }

        // Numeric count prefix: `1`-`9` starts or appends; `0` appends only if a count already started.
        if key.len() == 1 {
            let b = key.as_bytes()[0];
            if b.is_ascii_digit() {
                let d = (b - b'0') as usize;
                if let Some(prev) = self.count {
                    self.count = Some(prev.saturating_mul(10).saturating_add(d).min(MAX_VIM_COUNT));
                    return VimPrefixStep::Consumed;
                } else if d > 0 {
                    self.count = Some(d);
                    return VimPrefixStep::Consumed;
                }
                // Bare leading `0` passes through untouched.
            }
        }

        if key == "g" {
            self.pending_g = true;
            return VimPrefixStep::Consumed;
        }

        let count = self.count.take();
        VimPrefixStep::Execute { count }
    }
}

/// Step a 0-based index by signed `delta` (`+n` for `nj`, `-n` for `nk`), clamped to `0..len`.
pub fn step_index(cur: Option<usize>, len: usize, delta: isize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let last = (len - 1) as isize;
    let next = match cur {
        Some(i) => (i as isize + delta).clamp(0, last),
        None => {
            if delta > 0 {
                (delta - 1).clamp(0, last)
            } else if delta < 0 {
                (last + delta + 1).clamp(0, last)
            } else {
                0
            }
        }
    };
    Some(next as usize)
}

/// Resolve a 1-based Vim target (`5G` / `5gg`) to a 0-based index clamped to `0..len`.
pub fn goto_1based_index(len: usize, one_based: usize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    Some(one_based.saturating_sub(1).min(len - 1))
}

/// Step a circular 0-based index (e.g. search hits `3n` / `2N`) forward or backward by `steps`.
pub fn step_wrapped(cur: usize, len: usize, steps: usize, forward: bool) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let s = steps % len;
    if forward {
        Some((cur + s) % len)
    } else {
        Some((cur + len - s) % len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accumulates_multi_digit_counts_including_internal_zeros() {
        let mut st = VimPrefixState::default();
        assert_eq!(st.feed_key("1"), VimPrefixStep::Consumed);
        assert_eq!(st.display_label().as_deref(), Some("1"));
        assert_eq!(st.feed_key("0"), VimPrefixStep::Consumed);
        assert_eq!(st.display_label().as_deref(), Some("10"));
        assert_eq!(st.feed_key("k"), VimPrefixStep::Execute { count: Some(10) });
        assert!(!st.is_active());
    }

    #[test]
    fn preserves_count_across_shift_for_uppercase_motions() {
        let mut st = VimPrefixState::default();
        assert_eq!(st.feed_key("1"), VimPrefixStep::Consumed);
        assert_eq!(st.feed_key("2"), VimPrefixStep::Consumed);
        assert_eq!(st.feed_key("Shift"), VimPrefixStep::Consumed);
        assert_eq!(st.feed_key("G"), VimPrefixStep::Execute { count: Some(12) });
        assert!(!st.is_active());
    }

    #[test]
    fn handles_gg_with_and_without_count_and_global_chords() {
        let mut st = VimPrefixState::default();
        assert_eq!(st.feed_key("g"), VimPrefixStep::Consumed);
        assert_eq!(st.display_label().as_deref(), Some("g"));
        assert_eq!(st.feed_key("g"), VimPrefixStep::GotoTopOrLine { count: None });

        assert_eq!(st.feed_key("5"), VimPrefixStep::Consumed);
        assert_eq!(st.feed_key("g"), VimPrefixStep::Consumed);
        assert_eq!(st.display_label().as_deref(), Some("5g"));
        assert_eq!(st.feed_key("g"), VimPrefixStep::GotoTopOrLine { count: Some(5) });

        assert_eq!(st.feed_key("g"), VimPrefixStep::Consumed);
        assert_eq!(st.feed_key("l"), VimPrefixStep::DeferToGlobalChord);
        assert!(!st.is_active());
    }

    #[test]
    fn bare_zero_passes_through_and_escape_clears_pending_prefix() {
        let mut st = VimPrefixState::default();
        assert_eq!(st.feed_key("0"), VimPrefixStep::Execute { count: None });

        assert_eq!(st.feed_key("5"), VimPrefixStep::Consumed);
        assert_eq!(st.feed_key("Escape"), VimPrefixStep::Cleared);
        assert!(!st.is_active());
        assert_eq!(st.feed_key("Escape"), VimPrefixStep::Execute { count: None });
    }

    #[test]
    fn caps_count_at_max_and_clamps_indices() {
        let mut st = VimPrefixState::default();
        for k in ["9", "9", "9", "9"] {
            assert_eq!(st.feed_key(k), VimPrefixStep::Consumed);
        }
        assert_eq!(
            st.feed_key("j"),
            VimPrefixStep::Execute {
                count: Some(MAX_VIM_COUNT)
            }
        );

        assert_eq!(step_index(Some(2), 20, 5), Some(7));
        assert_eq!(step_index(Some(7), 20, -10), Some(0));
        assert_eq!(step_index(Some(18), 20, 5), Some(19));
        assert_eq!(step_index(None, 20, 5), Some(4));
        assert_eq!(goto_1based_index(20, 12), Some(11));
        assert_eq!(goto_1based_index(20, 99), Some(19));
        assert_eq!(step_wrapped(2, 5, 3, true), Some(0));
        assert_eq!(step_wrapped(1, 5, 3, false), Some(3));
    }
}
