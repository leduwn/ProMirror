//! OS-independent decision logic shared by the app, the bridge and the audio engine.
//! Nothing here touches Windows APIs, so every policy can be tested on any machine.

pub mod audio_route;
pub mod backoff;
pub mod jitter;
pub mod latency;
pub mod mdns;
pub mod pacer;
pub mod placement;
pub mod recovery;
pub mod resampler;
pub mod rotating_log;
