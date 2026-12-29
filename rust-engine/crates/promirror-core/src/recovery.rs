//! Decides how to get a frozen stream moving again.
//!
//! AirPlay sends one IDR at stream start and then P-frames only, so a decoder that lost its
//! references cannot resume by waiting. The watchdog first asks the sender for a keyframe and,
//! if none arrives, ends the session so the phone can open a fresh one.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryAction {
    RequestKeyframe,
    Reconnect,
}

/// Asks an AirPlay sender for an IDR, over the reverse event connection it opened to us.
///
/// The framing is what AirPlay receivers use for every event-channel command. Whether a given
/// iOS version honours `forceKeyFrame` during screen mirroring is not documented, so this is only
/// sent once the picture is already frozen, with [`RecoveryAction::Reconnect`] behind it.
pub fn force_keyframe_request(cseq: u32) -> Vec<u8> {
    // Binary plist of {"type": "forceKeyFrame"}.
    let mut plist = b"bplist00\xd1\x01\x02\x54type\x5dforceKeyFrame\x08\x0b\x10".to_vec();
    plist.extend_from_slice(&[0, 0, 0, 0, 0, 0, 1, 1]);
    for n in [3u64, 0, 30] {
        plist.extend_from_slice(&n.to_be_bytes());
    }
    let mut request = format!(
        "POST /command RTSP/1.0\r\nCSeq: {cseq}\r\nContent-Length: {}\r\n\
         Content-Type: application/x-apple-binary-plist\r\n\r\n",
        plist.len()
    )
    .into_bytes();
    request.extend_from_slice(&plist);
    request
}

/// Times (ms since the picture froze) at which a keyframe is requested.
const KEYFRAME_REQUESTS_MS: [u64; 2] = [150, 1_000];
const RECONNECT_MS: u64 = 3_000;

#[derive(Default, Debug)]
pub struct RecoveryWatchdog {
    frozen_since: Option<u64>,
    step: usize,
}

impl RecoveryWatchdog {
    /// `frozen_since_ms` is when the decoder first had to discard video for lack of an IDR, or
    /// `None` while the picture is live. Each action is returned once per freeze.
    pub fn poll(&mut self, now_ms: u64, frozen_since_ms: Option<u64>) -> Option<RecoveryAction> {
        if frozen_since_ms != self.frozen_since {
            self.frozen_since = frozen_since_ms;
            self.step = 0;
        }
        let elapsed = now_ms.saturating_sub(self.frozen_since?);
        if elapsed >= RECONNECT_MS && self.step <= KEYFRAME_REQUESTS_MS.len() {
            self.step = KEYFRAME_REQUESTS_MS.len() + 1;
            return Some(RecoveryAction::Reconnect);
        }
        if KEYFRAME_REQUESTS_MS.get(self.step).is_some_and(|due| elapsed >= *due) {
            self.step += 1;
            return Some(RecoveryAction::RequestKeyframe);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use RecoveryAction::*;

    #[test]
    fn escalates_once_per_freeze() {
        let mut w = RecoveryWatchdog::default();
        assert_eq!(w.poll(0, None), None);
        let actions: Vec<_> = (0..10_000)
            .step_by(25)
            .filter_map(|t| w.poll(1_000 + t, Some(1_000)).map(|a| (t, a)))
            .collect();
        assert_eq!(
            actions,
            [(150, RequestKeyframe), (1_000, RequestKeyframe), (3_000, Reconnect)]
        );
    }

    #[test]
    fn a_new_freeze_starts_over() {
        let mut w = RecoveryWatchdog::default();
        assert_eq!(w.poll(200, Some(0)), Some(RequestKeyframe));
        assert_eq!(w.poll(300, None), None);
        assert_eq!(w.poll(5_000, Some(4_990)), None);
        assert_eq!(w.poll(5_150, Some(4_990)), Some(RequestKeyframe));
    }

    #[test]
    fn a_late_first_poll_goes_straight_to_reconnect() {
        let mut w = RecoveryWatchdog::default();
        assert_eq!(w.poll(9_000, Some(0)), Some(Reconnect));
        assert_eq!(w.poll(9_025, Some(0)), None);
    }

    #[test]
    fn keyframe_request_declares_its_exact_body_length() {
        let req = force_keyframe_request(7);
        let split = req.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let head = std::str::from_utf8(&req[..split]).unwrap();
        assert!(head.contains(&format!("Content-Length: {}\r\n", req.len() - split)));
        assert!(req[split..].starts_with(b"bplist00"));
        // The offset table begins right after the last object.
        assert_eq!(&req[split + 30..split + 33], &[8, 11, 16]);
        if let Some(path) = std::env::var_os("PM_DUMP_PLIST") {
            std::fs::write(path, &req[split..]).unwrap();
        }
    }
}
