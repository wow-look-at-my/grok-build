//! Queue, cancellation, send-now, interjection, and rewind PTY coverage.

use crate::common;

#[path = "pty_e2e/auto_wake_cancel_preserves_queued_user_prompt.rs"]
mod auto_wake_cancel_preserves_queued_user_prompt;
#[path = "pty_e2e/auto_wake_cancel_via_esc_preserves_queued_user_prompt.rs"]
mod auto_wake_cancel_via_esc_preserves_queued_user_prompt;
#[path = "pty_e2e/auto_wake_cancel_via_stop_click_preserves_queued_user_prompt.rs"]
mod auto_wake_cancel_via_stop_click_preserves_queued_user_prompt;
#[path = "pty_e2e/bang_at_start_of_draft_runs_bash.rs"]
mod bang_at_start_of_draft_runs_bash;
#[path = "pty_e2e/bang_command_mid_turn_runs_before_the_turn_ends.rs"]
mod bang_command_mid_turn_runs_before_the_turn_ends;
#[path = "pty_e2e/bash_queued_mid_turn_drains_as_bash.rs"]
mod bash_queued_mid_turn_drains_as_bash;
#[path = "pty_e2e/cancel_discards_buffered_interjection.rs"]
mod cancel_discards_buffered_interjection;
#[path = "pty_e2e/cancel_then_resend_prompt_appears_once.rs"]
mod cancel_then_resend_prompt_appears_once;
#[path = "pty_e2e/claude_model_switch_keeps_thinking_summary.rs"]
mod claude_model_switch_keeps_thinking_summary;
#[path = "pty_e2e/compact_names_the_dense_summarization_model.rs"]
mod compact_names_the_dense_summarization_model;
#[path = "pty_e2e/ctrl_c_cancel_during_stream_recovers_cleanly.rs"]
mod ctrl_c_cancel_during_stream_recovers_cleanly;
#[path = "pty_e2e/ctrlc_after_activity_no_rewind_prompt_once.rs"]
mod ctrlc_after_activity_no_rewind_prompt_once;
#[path = "pty_e2e/ctrlc_with_queued_prompt_no_dup.rs"]
mod ctrlc_with_queued_prompt_no_dup;
#[path = "pty_e2e/edit_interject_lone_queued_row_keeps_tui_alive.rs"]
mod edit_interject_lone_queued_row_keeps_tui_alive;
#[path = "pty_e2e/empty_enter_delivers_both_queued_rows.rs"]
mod empty_enter_delivers_both_queued_rows;
#[path = "pty_e2e/empty_enter_delivers_queue_while_a_tool_runs.rs"]
mod empty_enter_delivers_queue_while_a_tool_runs;
#[path = "pty_e2e/empty_enter_interrupts_with_queued.rs"]
mod empty_enter_interrupts_with_queued;
#[path = "pty_e2e/esc_esc_clears_idle_prompt_into_the_stash.rs"]
mod esc_esc_clears_idle_prompt_into_the_stash;
#[path = "pty_e2e/esc_esc_opens_rewind_picker_silent_first_press.rs"]
mod esc_esc_opens_rewind_picker_silent_first_press;
#[path = "pty_e2e/esc_idle_empty_no_messages_is_swallowed_noop.rs"]
mod esc_idle_empty_no_messages_is_swallowed_noop;
#[path = "pty_e2e/esc_mid_turn_cancels_from_prompt_preserves_draft.rs"]
mod esc_mid_turn_cancels_from_prompt_preserves_draft;
#[path = "pty_e2e/esc_mid_turn_cancels_from_scrollback.rs"]
mod esc_mid_turn_cancels_from_scrollback;
#[path = "pty_e2e/goal_plan_is_published_in_explore_mode.rs"]
mod goal_plan_is_published_in_explore_mode;
#[path = "pty_e2e/goal_starts_in_explore_mode.rs"]
mod goal_starts_in_explore_mode;
#[path = "pty_e2e/goal_waits_on_background_work.rs"]
mod goal_waits_on_background_work;
#[path = "pty_e2e/interjection_keeps_the_cached_prefix.rs"]
mod interjection_keeps_the_cached_prefix;
#[path = "pty_e2e/mid_turn_slash_dropdown_esc_dismisses_not_cancel.rs"]
mod mid_turn_slash_dropdown_esc_dismisses_not_cancel;
#[path = "pty_e2e/queue_and_interjection_lifecycle.rs"]
mod queue_and_interjection_lifecycle;
#[path = "pty_e2e/queue_mode_delivers_follow_ups.rs"]
mod queue_mode_delivers_follow_ups;
#[path = "pty_e2e/queue_reorder_local_row_above_server_row.rs"]
mod queue_reorder_local_row_above_server_row;
#[path = "pty_e2e/queue_reorder_moves_row_up.rs"]
mod queue_reorder_moves_row_up;
#[path = "pty_e2e/queued_bash_promotion_renders_output_pty.rs"]
mod queued_bash_promotion_renders_output_pty;
#[path = "pty_e2e/queued_message_renders_once_not_twice.rs"]
mod queued_message_renders_once_not_twice;
#[path = "pty_e2e/removed_queued_prompt_never_sent.rs"]
mod removed_queued_prompt_never_sent;
#[path = "pty_e2e/rewind_after_compaction_with_missing_checkpoint.rs"]
mod rewind_after_compaction_with_missing_checkpoint;
#[path = "pty_e2e/send_now_tip_after_mid_turn_queue.rs"]
mod send_now_tip_after_mid_turn_queue;
#[path = "pty_e2e/send_then_ctrlc_rewinds_to_composer_no_history_dup.rs"]
mod send_then_ctrlc_rewinds_to_composer_no_history_dup;
#[path = "pty_e2e/shift_tab_plan_nudge_from_always_approve_enters_plan.rs"]
mod shift_tab_plan_nudge_from_always_approve_enters_plan;
#[path = "pty_e2e/steer_folds_follow_up_into_running_turn.rs"]
mod steer_folds_follow_up_into_running_turn;
#[path = "pty_e2e/structured_todos_gate_and_indent.rs"]
mod structured_todos_gate_and_indent;
#[path = "pty_e2e/turn_idles_on_background_work_over_messages.rs"]
mod turn_idles_on_background_work_over_messages;
#[path = "pty_e2e/up_focuses_queue_bottom_row.rs"]
mod up_focuses_queue_bottom_row;
#[path = "pty_e2e/verify_bashq_claim2_force_interject.rs"]
mod verify_bashq_claim2_force_interject;
#[path = "pty_e2e/verify_bashq_claim3_edit_keeps_bash.rs"]
mod verify_bashq_claim3_edit_keeps_bash;
