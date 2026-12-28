//! Threads that must not slow the work a person waits for.

/// Give the calling thread the lowest CPU priority. On Linux the threads it starts inherit it.
/// On macOS `setpriority(PRIO_PROCESS)` acts on the whole process, so the thread uses the background class.
pub(crate) fn lower_thread_priority() {
    #[cfg(target_os = "linux")]
    // SAFETY: gettid and setpriority read no memory; they only change this thread's nice value.
    let rc = unsafe {
        let tid = libc::gettid().cast_unsigned();
        libc::setpriority(libc::PRIO_PROCESS, tid, 19)
    };
    #[cfg(target_os = "macos")]
    // SAFETY: as above. PRIO_DARWIN_THREAD with a value of zero names the calling thread.
    let rc = unsafe { libc::setpriority(libc::PRIO_DARWIN_THREAD, 0, libc::PRIO_DARWIN_BG) };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let rc = 0;
    if rc != 0 {
        tracing::warn!(
            error = %std::io::Error::last_os_error(),
            "cannot lower a code index thread's priority; it runs at normal priority"
        );
    }
}

/// Each parser thread holds a syntax tree many times the size of its file.
const MAX_WARM_THREADS: usize = 4;

/// A pool of low-priority threads on half of the cores, up to [`MAX_WARM_THREADS`]. It ends with the value.
pub(crate) fn pool() -> Result<rayon::ThreadPool, rayon::ThreadPoolBuildError> {
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    rayon::ThreadPoolBuilder::new()
        .num_threads((cores / 2).clamp(1, MAX_WARM_THREADS))
        .thread_name(|n| format!("code-index-warm-{n}"))
        .start_handler(|_| lower_thread_priority())
        .build()
}
