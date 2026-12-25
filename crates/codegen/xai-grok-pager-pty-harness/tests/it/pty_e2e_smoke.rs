//! Basic PTY coverage: startup, input, rendering, permission-mode keys, and `grok wrap` command routing.

use crate::common;

#[path = "pty_e2e/agent_response.rs"]
mod agent_response;
#[path = "pty_e2e/auto_compact_top_row.rs"]
mod auto_compact_top_row;
#[path = "pty_e2e/board_view_reads_and_writes_the_peer_board.rs"]
mod board_view_reads_and_writes_the_peer_board;
#[path = "pty_e2e/connect_ui_timeout_env_override.rs"]
mod connect_ui_timeout_env_override;
#[path = "pty_e2e/dock_crowded_sections.rs"]
mod dock_crowded_sections;
#[path = "pty_e2e/dock_hover_stop_background_task.rs"]
mod dock_hover_stop_background_task;
#[path = "pty_e2e/doubled_lines_out_of_band_repro.rs"]
mod doubled_lines_out_of_band_repro;
#[path = "pty_e2e/drag_copy_is_markdown_pty.rs"]
mod drag_copy_is_markdown_pty;
#[path = "pty_e2e/embedded_mode_boots_without_hanging_on_blocked_backend.rs"]
mod embedded_mode_boots_without_hanging_on_blocked_backend;
#[path = "pty_e2e/first_prompt_waits_for_model_catalog.rs"]
mod first_prompt_waits_for_model_catalog;
#[path = "pty_e2e/hop_chain_route_dialog.rs"]
mod hop_chain_route_dialog;
#[path = "pty_e2e/initial_prompt_positional_auto_submits.rs"]
mod initial_prompt_positional_auto_submits;
#[path = "pty_e2e/input_echoes_at_idle_prompt.rs"]
mod input_echoes_at_idle_prompt;
#[path = "pty_e2e/memory_cost_is_visible.rs"]
mod memory_cost_is_visible;
#[path = "pty_e2e/memory_export_import_cli.rs"]
mod memory_export_import_cli;
#[path = "pty_e2e/memory_recall_uses_a_local_embedding_model.rs"]
pub(crate) mod memory_recall_uses_a_local_embedding_model;
#[path = "pty_e2e/plan_revise_empty_enter_does_not_approve.rs"]
mod plan_revise_empty_enter_does_not_approve;
#[path = "pty_e2e/provider_only_config_keeps_typed_prompt.rs"]
mod provider_only_config_keeps_typed_prompt;
#[path = "pty_e2e/question_tab_cycles_answers.rs"]
mod question_tab_cycles_answers;
#[path = "pty_e2e/quit_fence_bounded_when_terminal_silent.rs"]
mod quit_fence_bounded_when_terminal_silent;
#[path = "pty_e2e/quit_fence_consumes_kitty_release.rs"]
mod quit_fence_consumes_kitty_release;
#[path = "pty_e2e/quit_without_kitty_flags_sends_no_da1.rs"]
mod quit_without_kitty_flags_sends_no_da1;
#[path = "pty_e2e/renders_on_action.rs"]
mod renders_on_action;
#[path = "pty_e2e/requirements_version_failure_exits_2_with_guidance.rs"]
mod requirements_version_failure_exits_2_with_guidance;
#[path = "pty_e2e/retry_reason_wraps_in_full.rs"]
mod retry_reason_wraps_in_full;
#[path = "pty_e2e/shift_selection_key_encodings.rs"]
mod shift_selection_key_encodings;
#[path = "pty_e2e/shift_tab_in_session_cycles_mode.rs"]
mod shift_tab_in_session_cycles_mode;
#[path = "pty_e2e/shift_tab_on_welcome_starts_session_in_plan_mode.rs"]
mod shift_tab_on_welcome_starts_session_in_plan_mode;
#[path = "pty_e2e/small_screen_tip_survives_slow_turn.rs"]
mod small_screen_tip_survives_slow_turn;
#[path = "pty_e2e/tab_focuses_scrollback.rs"]
mod tab_focuses_scrollback;
#[path = "pty_e2e/waiting_for_model_label.rs"]
mod waiting_for_model_label;
#[path = "pty_e2e/welcome_screen.rs"]
mod welcome_screen;
#[path = "pty_e2e/welcome_screen_braille_logo_renders_correctly.rs"]
mod welcome_screen_braille_logo_renders_correctly;
#[path = "pty_e2e/wrap_appearance_env_advertised_through_shell.rs"]
mod wrap_appearance_env_advertised_through_shell;
#[path = "pty_e2e/wrap_child_killed_with_latched_modes_restores_terminal.rs"]
mod wrap_child_killed_with_latched_modes_restores_terminal;
#[path = "pty_e2e/wrap_clean_exit_stays_byte_transparent.rs"]
mod wrap_clean_exit_stays_byte_transparent;
#[path = "pty_e2e/wrap_echo_passthrough_and_exit_code.rs"]
mod wrap_echo_passthrough_and_exit_code;
#[path = "pty_e2e/wrap_explicit_path_not_found_fails_fast.rs"]
mod wrap_explicit_path_not_found_fails_fast;
#[path = "pty_e2e/wrap_not_found_alias_routes_via_shell_contract.rs"]
mod wrap_not_found_alias_routes_via_shell_contract;
#[path = "pty_e2e/wrap_osc52_sink_env_advertised_through_shell.rs"]
mod wrap_osc52_sink_env_advertised_through_shell;
#[path = "pty_e2e/wrap_sigterm_restores_terminal_and_exit_code.rs"]
mod wrap_sigterm_restores_terminal_and_exit_code;
#[path = "pty_e2e/wrap_single_string_routes_via_shell.rs"]
mod wrap_single_string_routes_via_shell;
#[path = "pty_e2e/writer_blocked_tty_keeps_loop_alive.rs"]
mod writer_blocked_tty_keeps_loop_alive;
