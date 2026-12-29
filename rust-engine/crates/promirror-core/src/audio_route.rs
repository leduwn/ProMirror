//! Chooses which audio source is heard when several devices are connected.

/// Ranks sources for playback: the focused one if it is alive, else the one already playing,
/// else the first alive one. Never returns silence while something is alive.
pub fn select_audible(focus: u32, current: u32, alive: impl Iterator<Item = u32> + Clone) -> u32 {
    let is_alive = |id: u32| id != 0 && alive.clone().any(|a| a == id);
    if is_alive(focus) {
        focus
    } else if is_alive(current) {
        current
    } else {
        alive.into_iter().next().unwrap_or(0)
    }
}

/// Audio sessions opened by phones, matched to the phone that owns them.
///
/// The audio library does not say which phone opened a session, so [`open`](Self::open) infers
/// it. That only matters with two or more phones: a lone session is always audible, so a wrong
/// or missing owner can never mute a single phone.
#[derive(Default, Debug)]
pub struct AudioRouter<P> {
    sessions: Vec<(u32, Option<P>)>,
    focus: Option<P>,
    playing: u32,
}

impl<P: Copy + Eq> AudioRouter<P> {
    pub const fn new() -> Self {
        Self { sessions: Vec::new(), focus: None, playing: 0 }
    }

    /// `phones` are the ones mirroring now; `last_contact` most recently connected, and
    /// `just_connected` tells whether that was a moment ago. A phone opens its sound right after
    /// connecting. Later on, the owner is the only phone still without sound, or else the last
    /// one to make contact.
    pub fn open(
        &mut self,
        audio_id: u32,
        phones: &[P],
        last_contact: Option<P>,
        just_connected: bool,
    ) {
        let mut silent = phones
            .iter()
            .chain(&last_contact)
            .filter(|p| !self.sessions.iter().any(|(_, o)| *o == Some(**p)));
        let owner = match silent.next() {
            Some(only) if !just_connected && silent.all(|p| p == only) => Some(*only),
            _ => last_contact,
        };
        self.sessions.push((audio_id, owner));
        self.update();
    }

    pub fn close(&mut self, audio_id: u32) {
        self.sessions.retain(|(id, _)| *id != audio_id);
        self.update();
    }

    pub fn set_focus(&mut self, owner: Option<P>) {
        self.focus = owner;
        self.update();
    }

    /// The one session that should be heard now, or 0 when there is none.
    pub fn audible(&self) -> u32 {
        self.playing
    }

    fn update(&mut self) {
        // The newest session of a phone replaces its older ones, which iOS leaves behind briefly.
        let newest = |owner: Option<P>| self.sessions.iter().rev().find(|(_, o)| *o == owner);
        let playing = self.sessions.iter().find(|(id, _)| *id == self.playing);
        self.playing = self
            .focus
            .and_then(|f| newest(Some(f)))
            .or_else(|| playing.and_then(|(_, owner)| newest(*owner)))
            .or(self.sessions.first())
            .map_or(0, |(id, _)| *id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_single_phone_is_never_muted_by_a_mismatched_focus() {
        let mut r = AudioRouter::new();
        r.set_focus(Some('b'));
        for id in 1..50 {
            r.open(id, &[], (id % 2 == 0).then_some('a'), true);
            assert_eq!(r.audible(), id);
            r.close(id);
            assert_eq!(r.audible(), 0);
        }
    }

    #[test]
    fn focus_switches_between_two_phones_and_survives_a_restarted_session() {
        let mut r = AudioRouter::new();
        r.open(1, &['a'], Some('a'), true);
        r.open(2, &['a', 'b'], Some('b'), true);
        assert_eq!(r.audible(), 1);
        r.set_focus(Some('b'));
        assert_eq!(r.audible(), 2);
        // Phone b restarts its sound; a was the last to make contact, but only b is silent.
        r.close(2);
        assert_eq!(r.audible(), 1);
        r.open(3, &['a', 'b'], Some('a'), false);
        assert_eq!(r.audible(), 3);
        r.close(3);
        assert_eq!(r.audible(), 1);
    }

    #[test]
    fn a_reopened_session_takes_over_before_the_old_one_closes() {
        let mut r = AudioRouter::new();
        r.open(1, &['a'], Some('a'), true);
        r.open(2, &['a'], Some('a'), false);
        assert_eq!(r.audible(), 2);
        r.open(3, &['a', 'b'], Some('b'), true);
        assert_eq!(r.audible(), 2);
    }

    #[test]
    fn a_returning_phone_keeps_its_sound_while_another_mirrors_silently() {
        let mut r = AudioRouter::new();
        r.open(1, &['a', 'b'], Some('a'), true);
        r.set_focus(Some('a'));
        // Phone a drops off Wi-Fi and is back before its old session is known to be dead.
        r.open(2, &['a', 'b'], Some('a'), true);
        assert_eq!(r.audible(), 2);
        r.close(1);
        assert_eq!(r.audible(), 2);
        r.open(3, &['a', 'b'], Some('a'), false);
        r.set_focus(Some('b'));
        assert_eq!(r.audible(), 3);
    }

    #[test]
    fn selection_falls_back_instead_of_going_silent() {
        assert_eq!(select_audible(7, 0, [3, 7].into_iter()), 7);
        assert_eq!(select_audible(9, 3, [3, 7].into_iter()), 3);
        assert_eq!(select_audible(0, 0, [3, 7].into_iter()), 3);
        assert_eq!(select_audible(5, 5, std::iter::empty()), 0);
    }
}
