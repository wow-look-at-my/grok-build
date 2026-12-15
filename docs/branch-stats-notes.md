# Branch-stats notes

- The status bar shows `↑ahead ↓behind +ins -del` after the branch name (`branch_stats.rs`, drawn in `agent_view/render.rs`). A count of zero is not drawn.
- Ahead/behind is against the branch the checkout tracks. The order is. The current branch's local ref is never its own base, so a branch tracking `origin/<name>` compares against that remote copy.
- The +/- counts are the working tree against HEAD: staged, unstaged, and untracked files git does not ignore.
- A refresh reads the working tree off-thread, not on the render path. One refresh runs for a directory at a time (`Entry::in_flight`), and one computes at a time in the process (`COMPUTE_GATE`). While it runs, the bar shows the last stats.
- The next refresh waits `cooldown_after` from the END of the last one. That is `REFRESH_COOLDOWN`, or `COOLDOWN_FACTOR` times the run time of a slow refresh, up to `MAX_COOLDOWN`. Never start the timer with the refresh. A scan slower than the timer then starts one more thread on each tick.
- Ahead/behind is one walk (`git_repo/ahead_behind.rs` in `xai-grok-workspace`). `graph_ahead_behind` keeps the result for the pair of commit ids, so a refresh walks again only after a ref moves. A walk that reads more than `COMMIT_BUDGET` commits stops, and the bar shows `↑↓?`. That result is kept too.
- The scan skips submodules. A submodule adds no lines, and gix runs a nested status scan with no thread limit for each.
- The +/- counts are a full work-tree scan, as costly as `git status`. A refresh reuses the last scan until the shared watcher's `ChangeCounter` moves or the HEAD tree changes (`cached_line_stats`). With no watcher, the scan runs at most once each `UNWATCHED_SCAN_INTERVAL`, and a warning names the cause. Never scan on each refresh: every idle pager then keeps several cores busy.
- Each refresh runs on its own short thread at the lowest CPU priority (`lower_thread_priority`): the highest nice value on Linux. This also covers which the scan's gix workers inherit, and the background class on macOS. Not the blocking pool: an unprivileged thread cannot raise its priority again. A pool thread will keep it for unrelated work.
