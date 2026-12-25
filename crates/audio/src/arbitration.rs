//! Stream-class arbitration (design §2.3).
//!
//! Within a turn TTS phrases are sequenced by the session layer; at the
//! audio plane level arbitration enforces the simple policy: `sfx` and
//! `content` always mix in; a new `response` queues behind an active
//! response; announcements queue behind an active response/announcement and
//! only interrupt (with a short fade) when marked urgent.

use media_hub_protocol::StreamClass;

/// Which blocking classes are currently playing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ActiveClasses {
    pub response: bool,
    pub announcement: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Start playing immediately (mixing with existing streams).
    PlayNow,
    /// Wait in the announcement/response queue until the blocker finishes.
    Queue,
    /// Fade out the currently active blocking stream(s) and start now.
    PreemptThenPlay,
}

/// Decide how a requested stream of `class` (optionally `urgent`) is handled.
pub fn decide(class: StreamClass, urgent: bool, active: &ActiveClasses) -> Decision {
    match class {
        StreamClass::Sfx | StreamClass::Content => Decision::PlayNow,
        StreamClass::Response => {
            if active.response {
                Decision::Queue
            } else {
                Decision::PlayNow
            }
        }
        StreamClass::Announcement => {
            if !active.response && !active.announcement {
                Decision::PlayNow
            } else if urgent {
                Decision::PreemptThenPlay
            } else {
                Decision::Queue
            }
        }
    }
}

/// Update the active blocking set after a clip of `class` starts.
pub fn note_stopped(active: &mut ActiveClasses, class: StreamClass) {
    match class {
        StreamClass::Response => active.response = false,
        StreamClass::Announcement => active.announcement = false,
        StreamClass::Sfx | StreamClass::Content => {}
    }
}

/// Update the active blocking set after a clip of `class` finishes/fades.
pub fn note_started(active: &mut ActiveClasses, class: StreamClass) {
    match class {
        StreamClass::Response => active.response = true,
        StreamClass::Announcement => active.announcement = true,
        StreamClass::Sfx | StreamClass::Content => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arbitration_matrix() {
        let none = ActiveClasses::default();
        let response = ActiveClasses {
            response: true,
            announcement: false,
        };
        let announcement = ActiveClasses {
            response: false,
            announcement: true,
        };
        let both = ActiveClasses {
            response: true,
            announcement: true,
        };

        // sfx and content always mix in immediately.
        for active in [none, response, announcement, both] {
            assert_eq!(decide(StreamClass::Sfx, false, &active), Decision::PlayNow);
            assert_eq!(
                decide(StreamClass::Content, false, &active),
                Decision::PlayNow
            );
        }

        // Responses sequence behind an active response.
        assert_eq!(
            decide(StreamClass::Response, false, &none),
            Decision::PlayNow
        );
        assert_eq!(
            decide(StreamClass::Response, false, &response),
            Decision::Queue
        );
        assert_eq!(
            decide(StreamClass::Response, true, &response),
            Decision::Queue
        );

        // Announcements queue behind a response/announcement unless urgent.
        assert_eq!(
            decide(StreamClass::Announcement, false, &none),
            Decision::PlayNow
        );
        assert_eq!(
            decide(StreamClass::Announcement, false, &response),
            Decision::Queue
        );
        assert_eq!(
            decide(StreamClass::Announcement, false, &announcement),
            Decision::Queue
        );
        assert_eq!(
            decide(StreamClass::Announcement, true, &response),
            Decision::PreemptThenPlay
        );
        assert_eq!(
            decide(StreamClass::Announcement, true, &announcement),
            Decision::PreemptThenPlay
        );
        assert_eq!(
            decide(StreamClass::Announcement, true, &none),
            Decision::PlayNow
        );
        assert_eq!(
            decide(StreamClass::Announcement, false, &both),
            Decision::Queue
        );
    }

    #[test]
    fn active_class_helpers() {
        let mut active = ActiveClasses::default();
        note_started(&mut active, StreamClass::Response);
        assert!(active.response && !active.announcement);
        note_started(&mut active, StreamClass::Sfx);
        assert!(active.response && !active.announcement);
        note_stopped(&mut active, StreamClass::Response);
        assert!(!active.response);
        note_started(&mut active, StreamClass::Announcement);
        dot_announcement(&active);
        note_stopped(&mut active, StreamClass::Announcement);
        assert_eq!(active, ActiveClasses::default());
    }

    fn dot_announcement(active: &ActiveClasses) {
        assert!(active.announcement && !active.response);
    }
}
