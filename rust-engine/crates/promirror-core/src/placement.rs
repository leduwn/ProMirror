//! Which window shows a phone's picture, and how long a window waits for its phone.

/// Where a video stream comes from. The address is what survives a reconnect: the phone gets a
/// new session and a new stream, but keeps its address.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Origin {
    pub usb: bool,
    pub session: Option<u64>,
    pub addr: Option<String>,
}

/// What a window is currently used for.
#[derive(Debug, Clone, Copy)]
pub struct WindowUse<'a> {
    pub mirroring: bool,
    pub stream: Option<u32>,
    pub usb: bool,
    pub session: Option<u64>,
    pub addr: Option<&'a str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// The stream is already shown there.
    Bound(usize),
    /// The same phone's window, which keeps its size, position and settings.
    Resume(usize),
    /// A window that shows no phone.
    Idle(usize),
    New,
}

pub fn place_stream(windows: &[WindowUse], stream: u32, origin: &Origin) -> Placement {
    let find = |test: &dyn Fn(&WindowUse) -> bool| windows.iter().position(test);
    if let Some(i) = find(&|w| w.stream == Some(stream)) {
        return Placement::Bound(i);
    }
    let same_transport = |w: &WindowUse| w.mirroring && w.usb == origin.usb;
    let resumed = find(&|w| same_transport(w) && w.session.is_some() && w.session == origin.session)
        .or_else(|| find(&|w| same_transport(w) && w.addr.is_some() && w.addr == origin.addr.as_deref()))
        // Without an address on either side, all that is known is that this window lost its video.
        .or_else(|| {
            find(&|w| {
                same_transport(w)
                    && w.stream.is_none()
                    && (w.addr.is_none() || origin.addr.is_none())
            })
        });
    match resumed {
        Some(i) => Placement::Resume(i),
        None => find(&|w| !w.mirroring).map_or(Placement::New, Placement::Idle),
    }
}

/// Why an AirPlay session ended, as reported by the receiver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    /// We asked for it.
    Closed,
    /// The same phone opened another session.
    Replaced,
    /// The phone stopped mirroring.
    Ended,
    /// The connection broke.
    Lost,
}

impl EndReason {
    pub fn parse(s: &str) -> Self {
        match s {
            "closed" => Self::Closed,
            "replaced" => Self::Replaced,
            "lost" => Self::Lost,
            _ => Self::Ended,
        }
    }
}

/// What it means when the receiver library reports that a phone's control connection is over,
/// which it does both when the phone stops mirroring and when that connection times out.
/// `None`: the report is about an earlier session and says nothing about this one.
///
/// * `age_ms`: how long the session has been running.
/// * `silent_ms`: how long ago the phone last sent anything on it.
/// * `follows_broken`: the same phone's previous session did not end properly.
pub fn control_closed(age_ms: u64, silent_ms: u64, follows_broken: bool) -> Option<EndReason> {
    // A dead connection is given up after about 13 s.
    if follows_broken && age_ms < 20_000 {
        None
    } else if silent_ms >= 2_000 {
        Some(EndReason::Lost)
    } else {
        Some(EndReason::Ended)
    }
}

/// How long to keep a window, with its last picture, for the phone to come back.
/// `recovering` means we ended the session ourselves to get a frozen picture moving.
pub fn wait_for_return_ms(reason: EndReason, recovering: bool) -> u64 {
    match reason {
        _ if recovering => 20_000,
        EndReason::Lost => 20_000,
        EndReason::Replaced => 5_000,
        EndReason::Closed | EndReason::Ended => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOME: WindowUse =
        WindowUse { mirroring: false, stream: None, usb: false, session: None, addr: None };

    fn phone(stream: Option<u32>, session: u64, addr: &str) -> WindowUse<'_> {
        WindowUse { mirroring: true, stream, session: Some(session), addr: Some(addr), ..HOME }
    }

    fn airplay(session: u64, addr: &str) -> Origin {
        Origin { usb: false, session: Some(session), addr: Some(addr.into()) }
    }

    #[test]
    fn first_phone_uses_the_home_window_and_the_second_opens_its_own() {
        assert_eq!(place_stream(&[HOME], 5, &airplay(1, "a")), Placement::Idle(0));
        let windows = [phone(Some(5), 1, "a")];
        assert_eq!(place_stream(&windows, 5, &airplay(1, "a")), Placement::Bound(0));
        assert_eq!(place_stream(&windows, 6, &airplay(2, "b")), Placement::New);
    }

    #[test]
    fn a_returning_phone_gets_its_own_window_back() {
        // Both phones dropped off Wi-Fi together; "b" returns first.
        let windows = [phone(None, 1, "a"), phone(None, 2, "b")];
        assert_eq!(place_stream(&windows, 9, &airplay(3, "b")), Placement::Resume(1));
        assert_eq!(place_stream(&windows, 10, &airplay(4, "a")), Placement::Resume(0));
        // Even before the old session is known to be dead.
        let windows = [phone(Some(7), 1, "a")];
        assert_eq!(place_stream(&windows, 9, &airplay(2, "a")), Placement::Resume(0));
    }

    #[test]
    fn a_timed_out_control_connection_is_not_taken_for_a_stop() {
        assert_eq!(control_closed(60_000, 30, false), Some(EndReason::Ended));
        assert_eq!(control_closed(3_000, 30, false), Some(EndReason::Ended));
        // Wi-Fi dropped: the window waits for the phone.
        assert_eq!(control_closed(60_000, 13_000, false), Some(EndReason::Lost));
        // The phone is already back; this is its old connection timing out.
        assert_eq!(control_closed(9_000, 30, true), None);
        assert_eq!(control_closed(60_000, 30, true), Some(EndReason::Ended));
    }

    #[test]
    fn a_new_stream_in_the_same_session_keeps_the_window() {
        let windows = [phone(None, 1, "a"), phone(Some(8), 2, "b")];
        assert_eq!(place_stream(&windows, 9, &airplay(2, "b")), Placement::Resume(1));
    }

    #[test]
    fn a_stranger_never_takes_a_window_that_is_waiting_for_its_phone() {
        let windows = [phone(None, 1, "a")];
        assert_eq!(place_stream(&windows, 9, &airplay(2, "b")), Placement::New);
        let usb = Origin { usb: true, ..Origin::default() };
        assert_eq!(place_stream(&windows, 9, &usb), Placement::New);
    }

    #[test]
    fn a_receiver_that_reports_no_identity_falls_back_to_the_window_without_video() {
        let nameless = WindowUse { mirroring: true, ..HOME };
        let windows = [WindowUse { stream: Some(4), ..nameless }, nameless];
        assert_eq!(place_stream(&windows, 9, &Origin::default()), Placement::Resume(1));
        let usb = WindowUse { usb: true, ..nameless };
        let origin = Origin { usb: true, ..Origin::default() };
        assert_eq!(place_stream(&[usb], 9, &origin), Placement::Resume(0));
    }

    #[test]
    fn only_an_unwanted_end_keeps_the_window() {
        assert_eq!(wait_for_return_ms(EndReason::parse("ended"), false), 0);
        assert_eq!(wait_for_return_ms(EndReason::parse("closed"), false), 0);
        assert!(wait_for_return_ms(EndReason::parse("lost"), false) > 0);
        assert!(wait_for_return_ms(EndReason::parse("replaced"), false) > 0);
        assert!(wait_for_return_ms(EndReason::parse("closed"), true) > 0);
        assert_eq!(EndReason::parse(""), EndReason::Ended);
    }
}
