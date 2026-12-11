//! (Local.) The profile of a profile-gathering build (`-C profile-generate`, built with
//! `--cfg larp_pgo_gen`) written to its file every 30 s of play: the profile runtime writes only
//! at a C `exit`, which a title that ends the process itself never reaches. The file is the one
//! `LLVM_PROFILE_FILE` names (no `%m` in it: each write then replaces the last with the counts
//! since the start). Not compiled into any other build.

use std::time::Duration;

unsafe extern "C" {
    /// The profile runtime's own writer (compiler-rt `InstrProfilingFile.c`); 0 when written.
    fn __llvm_profile_write_file() -> i32;
}

/// Starts the writer, once: called at the title's first frame.
pub(crate) fn start() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let write = || {
            let mut said = false;
            loop {
                std::thread::sleep(Duration::from_secs(30));
                // SAFETY: the runtime's writer takes no arguments and may be called at any time; counters other
                // threads are adding to are read as they stand.
                let result = unsafe { __llvm_profile_write_file() };
                if !said {
                    said = true;
                    tracing::info!(result, "profile-gathering build: the profile is written every 30 s (LLVM_PROFILE_FILE)");
                }
            }
        };
        let _ = std::thread::Builder::new().name("larp-profile-write".into()).spawn(write);
    });
}
