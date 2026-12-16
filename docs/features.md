# Features

One row per user-visible feature: what it does, where the code is, which test
covers it, and its status. Paths are under `crates/`. A test marked
"(ignored)" needs the speech models or a macOS permission and runs only with
`--ignored`.

Status values:

- **works**: built and covered by tests that pass.
- **works, verified on hardware**: also observed on a real machine.
- **written, not run on real applications**: the code and its unit tests
  exist, but it has never acted on or read a real application. The
  development machine's terminal lacks the Accessibility and Input Monitoring
  permissions.
- **works against a scripted endpoint**: tested against a local stand-in
  server; no real model provider has been called.
- **not built**.

## Hearing

| Feature | What it does | Code | Test | Status |
|---|---|---|---|---|
| Microphone capture | Takes audio from the default input device, mono, without blocking the audio callback | `speech/src/mic.rs`, `speech/src/listener.rs` | `audio_becomes_events_until_the_source_ends`, `a_microphone_that_loses_audio_is_not_keeping_up` | works, verified on hardware |
| Streaming speech recognition | Reports words while you speak, on the device | `speech/src/streaming.rs`, `speech/src/utterance.rs`, `speech/src/detector.rs`, `speech/src/transcriber.rs` | `words_are_reported_while_the_speaker_is_still_talking`, `hears_real_speech_from_its_first_word_faster_than_real_time` (ignored) | works |
| End of utterance by class | Waits 160 to 1500 ms of silence depending on what was said | `core/src/endpoint.rs`, `speech/src/utterance.rs` | `harmless_commands_undone_by_their_opposite_are_immediate`, `a_request_for_the_reasoning_model_is_final_after_the_request_silence`, `pauses_inside_a_request_are_measured` (ignored, `make bench`), `built_in_commands_are_dispatched_soon_after_the_last_word` (ignored) | works; measured on synthesized speech only |
| Settling the words | Hears the words again once more audio has arrived and uses that, unless only the first look was a built-in key-chord command | `speech/src/utterance.rs` | `a_command_the_second_look_garbles_stands_as_the_first_look_heard_it`, `a_pause_is_reported_once_when_the_words_settle_and_with_the_settled_words`, `of_two_different_commands_the_settled_one_wins` | works; not measured beyond the tests |
| Recordings as input | `listen --recording` and `transcribe` play WAV files through the recognizer | `speech/src/recording.rs`, `cli/src/commands/transcribe.rs` | `paced_playback_takes_as_long_as_the_recording`, `missing_models_are_reported_with_the_way_to_get_them` | works |
| Hold-to-talk | Listen only while a key is held | `core/src/session.rs` (`ListenMode::PushToTalk`) | `push_to_talk_listens_only_while_the_key_is_held` | not built: the session supports it, but no key produces it |

## Deciding

| Feature | What it does | Code | Test | Status |
|---|---|---|---|---|
| Built-in voice commands | "scroll down", "copy", "press command shift T", "open Safari", "type hello" without a model | `core/src/reflex.rs` | `recognizes_the_vocabulary`, `leaves_tasks_to_the_planner` | works |
| `highdive reflex` | Shows what a phrase does without a model | `cli/src/commands/reflex.rs` | `prints_the_command_line_for_a_built_in_phrase`, `says_when_the_safety_rules_would_ask_first` | works |
| Command language | The one-command-per-line language the model writes, parsed as each line arrives | `core/src/command.rs` | `a_command_is_emitted_the_moment_its_newline_arrives`, `parsing_arbitrary_text_never_panics` | works |
| `highdive parse` | Parses command lines into JSON actions | `cli/src/commands/parse.rs` | `writes_one_json_object_per_valid_command` | works |
| Session state machine | One action at a time, streaming plans, stale answers ignored | `core/src/session.rs` | `plan_lines_run_as_they_stream_one_at_a_time`, `ordering_invariants_hold_for_any_event_sequence` | works |
| Safety rules | Asks before consequential actions; refuses destructive shell commands | `core/src/safety.rs`, `core/src/session.rs` | `consequential_chords_need_confirmation`, `destructive_commands_are_denied_in_any_spelling`, `return_after_typing_needs_approval_when_the_model_wrote_it` | works |
| Approval by voice | "yes" or "no" answers an action waiting for approval | `core/src/session.rs`, `cli/src/commands/listen.rs` | `saying_yes_approves_the_action_waiting_for_approval`, `only_the_exact_answer_words_answer_a_confirmation` | works |
| Spoken stop | "stop", and while a task runs "wait" or "no no", halts it | `core/src/session.rs`, `core/src/reflex.rs` | `stop_is_heard_on_the_first_words_while_a_task_runs`, `stopping_is_heard_in_many_forms_while_something_runs` | works |
| Kill switch | Drops every action dispatched before an interruption | `core/src/kill.rs`, `runtime/src/brain.rs` | `tripping_invalidates_earlier_epochs`, `saying_stop_advances_the_kill_switch_and_later_work_uses_the_new_epoch` | works |

## Reasoning model

| Feature | What it does | Code | Test | Status |
|---|---|---|---|---|
| Two dialects | OpenAI-compatible chat completions and Anthropic's Messages API, streamed, with an API key or a sign-in token | `planner/src/wire.rs`, `planner/src/transport.rs` | `a_plan_streams_to_the_session_under_the_identifier_it_was_asked_with`, `an_anthropic_answer_passes_on_its_text_and_keeps_its_thinking`, `anthropic_is_sent_a_sign_in_token_as_a_bearer_and_no_key` | works against a scripted endpoint |
| Request at the pause | Sends the request when you pause, with the screen read at that moment; `--no-speculation` turns it off | `planner/src/planner.rs` | `an_answer_started_while_the_speaker_paused_is_the_one_passed_on`, `going_on_after_a_pause_discards_the_early_answer`, `an_early_request_shows_the_screen_as_it_was_at_the_pause_not_when_speech_began` | works against a scripted endpoint |
| Warming | Shows a model the screen as soon as a request starts to form (`--warm`); no plan is made from that reading | `planner/src/planner.rs`, `planner/src/wire.rs` | `a_model_on_this_machine_is_shown_the_screen_as_soon_as_someone_speaks`, `warming_suits_the_endpoint_unless_told_otherwise`, `a_warm_up_reading_is_never_the_one_a_plan_is_made_from` | works against a scripted endpoint |
| A fresh screen for every plan | The screen is read for each request at the pause or when the request is made, and no reading is kept for a later one | `planner/src/planner.rs` | `a_request_after_a_built_in_command_shows_the_screen_as_it_is_at_the_request`, `no_reading_outlives_a_cancelled_request` | works against a scripted endpoint |
| Multi-step tasks | The model writes `look`, sees the new screen and what it already did | `core/src/session.rs`, `planner/src/prompt.rs` | `a_later_step_tells_the_model_what_it_has_already_carried_out`, `a_task_that_keeps_looking_is_stopped` | works against a scripted endpoint |
| Key and token handling | A key only from the named variable, or for Anthropic's own service from `ANTHROPIC_API_KEY`; a sign-in token only from `ANTHROPIC_AUTH_TOKEN`, only for Anthropic's own service and only when no key is set; never in the clear; never printed | `planner/src/endpoint.rs`, `cli/src/commands/listen.rs` | `a_key_is_never_sent_in_the_clear_to_another_machine`, `a_sign_in_token_is_never_sent_in_the_clear_to_another_machine_either`, `no_other_variable_is_read_unless_the_endpoint_is_anthropic_itself`, `anthropic_itself_takes_a_sign_in_token_only_when_no_key_is_set`, `a_sign_in_token_is_used_only_for_anthropic_itself`, `no_credential_appears_when_an_endpoint_is_printed`, `the_start_up_line_says_only_whether_a_credential_is_set` | works |
| `listen` with a model | A spoken request planned by a model, end to end | `cli/src/commands/listen.rs` | `a_spoken_request_is_planned_by_the_model_and_the_session_ends_on_its_own` (ignored) | works against a scripted endpoint |

## Seeing and acting (macOS)

| Feature | What it does | Code | Test | Status |
|---|---|---|---|---|
| Reading the window | The frontmost window as numbered controls, within a time budget; controls scrolled out of view are left out, and a reading that is not the whole window says so | `macos/src/ax.rs`, `core/src/render.rs` | `a_table_is_walked_through_its_visible_rows_only`, `a_control_scrolled_out_of_its_scroll_area_is_skipped_though_still_inside_the_window`, `a_window_that_cannot_be_read_is_an_application_not_responding`, `a_reading_that_is_not_the_whole_window_says_why_on_its_last_line`, `renders_one_line_per_element`, `the_frontmost_window_reads_as_elements_within_the_budget` (ignored) | written, not run on real applications |
| Password fields | Their value is never read | `macos/src/ax.rs` | `a_password_fields_value_is_never_requested` | written, not run on real applications |
| `highdive snapshot` | Prints the focused window as the model sees it, or as JSON | `cli/src/commands/snapshot.rs` | none of its own | written, not run on real applications |
| Pressing, focusing, setting fields | Acts on a control by number through the accessibility API, only if it still has the role, place and name it was approved with and the kill switch has not advanced since it was read back | `macos/src/ax.rs`, `macos/src/hands.rs` | `acting_before_any_snapshot_is_an_error`, `a_control_renamed_in_place_is_not_the_one_approved`, `nothing_acts_once_the_user_takes_over_during_the_check`, `an_action_the_application_answers_late_is_done_not_failed`, `a_failed_reading_leaves_no_earlier_element_addressable` | written, not run on real applications |
| Keys, clicks, scrolling, typing | Synthetic input, by the character on the key in the layout in force when the chord is pressed; a click or scroll on a control aims at the part of it that can be seen | `macos/src/input.rs`, `macos/src/ax.rs` | `a_character_is_typed_by_the_key_that_carries_it_on_this_layout`, `a_shortcut_uses_the_table_the_layout_has_for_command`, `the_layout_is_read_again_only_when_the_input_source_has_changed`, `a_chord_keeps_the_bits_the_system_put_on_the_key`, `a_long_scroll_is_posted_as_several_events_of_a_few_lines`, `a_pointer_aims_at_the_centre_of_what_can_be_seen`, `nothing_is_posted_once_the_kill_switch_has_advanced` | written, not run on real applications |
| Secure keyboard entry | Refuses to act while another application has it on, since the keyboard could not stop a task | `macos/src/hands.rs`, `macos/src/input.rs` | `nothing_acts_while_secure_keyboard_entry_is_on` | written, not run on real applications |
| Opening an application | `open "Safari"` | `macos/src/hands.rs` | `an_application_that_does_not_exist_cannot_be_opened` | written, not run on real applications |
| Noticing you take over; Escape twice | A key, click, scroll or burst of pointer motion yields; Escape twice stops everything, a held Escape does not; a monitor the system switched off counts as a takeover | `core/src/arbiter.rs`, `macos/src/monitor.rs` | `escape_twice_within_the_window_is_an_emergency_stop`, `a_held_escape_repeating_is_not_a_second_press`, `a_tap_switched_off_while_a_task_runs_counts_as_a_takeover`, `a_tap_that_cannot_be_switched_back_on_stops_the_session`, `a_monitor_starts_and_stops_cleanly` (ignored) | written, not run on real applications |
| `listen --live` | Carries the actions out | `cli/src/commands/listen.rs` | `a_recording_cannot_drive_live_actions` | written, never run |
| Screen capture | For applications with no accessibility tree | none | none | not built |

## Measuring and diagnosing

| Feature | What it does | Code | Test | Status |
|---|---|---|---|---|
| Trace | Records every event and effect, one numbered JSON object per line | `runtime/src/trace.rs` | `a_trace_reads_back_exactly_as_recorded`, `entries_are_numbered_in_the_order_they_were_recorded` | works |
| Latency report, `highdive replay` | Where the time went, per utterance, to the dispatch of the first action and to when it was done; warns when the trace has gaps | `core/src/latency.rs`, `cli/src/commands/replay.rs` | `splits_an_utterance_into_its_stages`, `prints_a_row_per_utterance_and_a_summary`, `the_median_of_an_even_number_of_utterances_is_the_slower_middle_one`, `a_trace_with_a_gap_in_its_numbers_is_reported_as_incomplete` | works |
| `make verify` | Builds `highdive` and drives it end to end without a microphone or acting on the machine, keeping the evidence in `target/verify/` | `scripts/verify.sh` | the script itself | works |
| `highdive doctor` | Permissions, models, keyboard layout, a short microphone test | `cli/src/commands/doctor.rs` | `is_ready_when_everything_required_is_in_place`, `a_microphone_that_sends_only_zeros_is_called_silent_with_the_way_to_fix_it` | works, verified on hardware |
| Device tiers | Classes the machine by memory; `doctor` prints the tier | `core/src/tier.rs` | `memory_decides_the_tier` | works; nothing but `doctor` uses it yet |

## Distribution

| Feature | What it does | Code | Test | Status |
|---|---|---|---|---|
| Linux container | The commands that need no desktop | `Dockerfile` | hadolint | written, never built |
| Release archive | Unsigned macOS binary on a version tag | `.github/workflows/release.yml` | actionlint | written, never run |
| Native Swift app | Overlay, hotkey, screen capture | none | none | not built |
| Code signing and notarization | | none | none | not built |
| Windows or Linux desktop | | none | none | not built |
