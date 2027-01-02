# duscope task runner. `just` lists the recipes; CONTRIBUTING.md has the workflow.

set shell := ["bash", "-euo", "pipefail", "-c"]

# Stripped release binary budget in bytes: the larger of the two release targets
# CI holds to it, measured plus 10% (P1-REL-01), again with the bundled SQLite
# at -O1 (P2-IDX-02, DEV-66), and again with thin LTO as phase 2 grew. Run
# 41263296119 (p2-qry-04-explain, 223cc43) measured x86_64 musl at 6,700,928
# bytes and arm64 macOS at 5,635,232; plus 10% is 7,371,021, so 7.38 MB. Abort
# on panic (P2-QRY-04) then took 13% off (4,889,664 bytes on arm64 macOS) and
# the budget stayed, as room for the rest of phase 2. Phase 2 ended at 7,352,256
# bytes on x86_64 musl (run 41977141494, 5beb5a9). Phase 3's first tools take it
# to 7,446,464 (P3-MCP-04 and P3-MCP-07), about half of P3-MCP-04's share being
# P3-MCP-03's registry, which a release build drops while no tool is registered.
# Plus 10% would pass the spec's 8 MB ceiling, so the budget is the ceiling
# (DEV-115). The 8 MB ceiling came from the proposal's size probe, which
# underestimated duscope's own code; with x86_64 musl at 7,823,296 bytes on
# main at 6b740b8c (run 42611223243) and phases 3 to 5 still to come, the
# ceiling is re-based once to 10 MB and the measured-plus-10% ratchet ends
# (P0-CI-03): the budget is the ceiling, packages report their size (the size
# job's comment posts it on every pull request to main) and do not re-derive it.
# With x86_64 musl at 9,999,840 bytes, 160 under the 10 MB, and packages still to
# come before 1.0, the ceiling is 11 MB (P5-CI-04). Full link-time optimisation
# would have given 876,544 bytes back, for a cold build of 115 to 117 s on four
# CPUs, of the 120 it may take.
size_budget := "11000000"

# Developer tools installed by `just setup`, mirrored in CONTRIBUTING.md.
cargo_deny_version := "0.20.2"
cargo_fuzz_version := "0.13.2"
cargo_llvm_cov_version := "0.9.1"
cargo_deb_version := "3.8.0"
# Embeds the dependency list in the binary `just deb` builds, as release.yml's
# cargo-dist builds do.
cargo_auditable_version := "0.7.7"
# Where release.yml's builds run cargo-auditable from (`just auditable-path`). It makes itself
# the workspace crates' RUSTC_WORKSPACE_WRAPPER by its own path, and cargo hashes that path
# into their -C metadata, so a build equals a release archive's binary only through this path
# (DEV-229).
cargo_auditable_dir := "/opt/duscope-build/bin"
cargo_dist_version := "0.33.1"
# The commit of dist's v0.33.1 tag: a tag can move, a commit cannot.
cargo_dist_rev := "665cb7d48902a30386857f8f679e1b1942876f06"
hyperfine_version := "2.0.0"
# Mutation testing of a change (`just mutants`).
cargo_mutants_version := "27.1.0"
# The nightly toolchain cargo fuzz runs on: a dated one, so a fuzz run reproduces (P2-TEST-01).
# `just setup` installs it; ci.yml's fuzz-smoke and nightly-fuzz.yml read it here.
fuzz_toolchain := "nightly-2026-10-23"
# The toolchain the `pixels` feature builds on (P4-TUI-07): ratatui-image's
# Sixel encoder, icy_sixel, quantises through quantette, which needs Rust 1.90,
# past the pinned 1.89 the default build keeps. `just setup` installs it; ci.yml's
# pixels job reads it here.
pixels_toolchain := "1.90"

default:
    @just --list

# Install the pinned toolchains and tools for this platform
setup:
    #!/usr/bin/env bash
    set -euo pipefail
    command -v rustup >/dev/null || { echo "setup: install rustup first (https://rustup.rs)" >&2; exit 1; }
    # The pinned toolchain from rust-toolchain.toml, plus llvm-tools for coverage.
    rustup toolchain install
    rustup component add rustfmt clippy llvm-tools-preview
    # stable builds the tools below and runs the msrv job's second leg; the dated nightly runs
    # `just fuzz`, and plain nightly `cargo +nightly fuzz`; pixels_toolchain runs `just pixels`.
    rustup toolchain install stable nightly {{fuzz_toolchain}} --profile minimal
    rustup toolchain install {{pixels_toolchain}} --profile minimal --component clippy
    case "$(uname -s)" in
      Darwin)
        # GNU du (installed as gdu) for the du parity checks, and bash 4 or later for the test
        # that runs ci.yml's changelog job (macOS ships 3.2); mandoc, xmllint and jq ship with macOS.
        brew install coreutils bash ;;
      Linux)
        sudo=""; [[ $(id -u) -eq 0 ]] || sudo=sudo
        $sudo apt-get update -qq
        $sudo env DEBIAN_FRONTEND=noninteractive apt-get install -y -qq build-essential mandoc lintian libxml2-utils reprepro jq musl-tools
        # The musl target the release builds and `just deb` use.
        rustup target add "$(uname -m)-unknown-linux-musl" ;;
      *) echo "setup: unsupported platform $(uname -s)" >&2; exit 1 ;;
    esac
    installed=$(rustup run stable cargo install --list)
    install() {  # crate version [cargo install arguments]
      if grep -q "^$1 v$2[: ]" <<<"$installed"; then echo "setup: $1 $2 already installed"; return; fi
      rustup run stable cargo install --locked "${@:3}"
    }
    install cargo-deny {{cargo_deny_version}} cargo-deny@{{cargo_deny_version}}
    install cargo-fuzz {{cargo_fuzz_version}} cargo-fuzz@{{cargo_fuzz_version}}
    install cargo-llvm-cov {{cargo_llvm_cov_version}} cargo-llvm-cov@{{cargo_llvm_cov_version}}
    install cargo-deb {{cargo_deb_version}} cargo-deb@{{cargo_deb_version}}
    install cargo-auditable {{cargo_auditable_version}} cargo-auditable@{{cargo_auditable_version}}
    install hyperfine {{hyperfine_version}} hyperfine@{{hyperfine_version}}
    install cargo-mutants {{cargo_mutants_version}} cargo-mutants@{{cargo_mutants_version}}
    # dist releases after 0.32 are published on GitHub only, not on crates.io.
    install cargo-dist {{cargo_dist_version}} --git https://github.com/axodotdev/cargo-dist --rev {{cargo_dist_rev}} cargo-dist
    cargo_bin="${CARGO_HOME:-$HOME/.cargo}/bin"
    command -v cargo >/dev/null || echo "setup: put rustup's cargo proxy on PATH (Homebrew: $(brew --prefix 2>/dev/null)/opt/rustup/bin)" >&2
    [[ ":$PATH:" == *":$cargo_bin:"* ]] || echo "setup: add $cargo_bin to PATH for hyperfine and dist" >&2

# fmt, clippy, tests, rustdoc and cargo deny (licences, bans, sources)
check: fmt clippy test docs deny

# check, plus the advisory database and the ignored platform tests (what CI runs)
check-full: check
    just deny advisories
    just platform-tests

# The ignored platform tests, named here: an #[ignore]d test joins them (and CI's platform
# job) only when it is listed. They mount filesystems, attach images and scan /, need root
# and skip without it; CI runs each test binary under `sudo -E`. Built in release for the
# scan of /, and for the test that a release build ignores the test variables (P5-SEC-06),
# for the one that `query --sql` keeps its deadline (P5-CORE-14), and for the one that the
# release binary imports no network socket or resolver call, but for the five FSEvents
# equality tests, built in debug: there the test clock dates every scan, as a release build does
# not, so the tree a test has just made lies years before its scan and outside the incremental
# rescan's volatile window (DEV-227).
# The system-tree du parity and the RSS budget run in nightly-bench.yml.
platform-tests:
    #!/usr/bin/env bash
    set -euo pipefail
    tests=(
      p1_walk_06_linux_mounts_are_crossed_confined_and_cycles_stopped
      p1_walk_06_linux_mount_ids_hold_for_same_device_binds_and_reused_ids
      p1_walk_06_macos_an_exfat_image_is_crossed_and_confined
      platform::macos::tests::p1_walk_07_a_scan_of_slash_counts_users_once
      platform::macos::tests::p5_walk_12_macos_run_as_root_another_users_writer_is_listed
      platform::macos::tests::p5_walk_17_macos_x_enters_the_data_volume_from_the_groups_root_alone
      platform::macos::tests::p5_walk_19_macos_a_hard_linked_folder_is_read_once
      platform::macos::tests::p5_core_28b_macos_a_folder_linked_since_the_plan_is_not_emptied
      p2_idx_02_a_full_tmpfs_fails_the_write_after_the_output
      p2_idx_07_linux_a_full_temporary_directory_does_not_fail_the_save
      p2_qry_01_linux_an_exfat_image_folds_case
      p2_qry_01_macos_an_exfat_image_folds_case
      p2_qry_01_macos_an_apfs_image_folds_case_and_nfc
      p2_qry_03_linux_a_mounted_image_has_unaccounted_bytes
      p2_qry_03_macos_a_mounted_image_has_unaccounted_bytes
      p5_walk_14_linux_the_blocks_held_back_for_root_are_not_missing
      p5_walk_14_macos_two_volumes_of_one_container_are_one_space
      p4_core_01_macos_a_trashed_file_round_trips_on_an_image
      marks::p4_tui_06_macos_mark_two_items_confirm_and_both_are_in_the_images_trash
      nav_eval::p4_test_01_macos_the_trash_tasks_move_a_file_on_an_image
      p5_mcp_01_macos_a_real_run_on_an_image_moves_only_the_named_items_to_the_trash
      p0_test_01_macos_a_detach_that_leaves_the_image_attached_fails
      p0_test_03_macos_a_detach_busy_for_six_seconds_succeeds
      p0_test_03_macos_a_detach_that_stays_busy_names_what_holds_it
      tests::p0_test_03_macos_an_image_hdiutil_cannot_detach_is_ejected
      p0_test_03_macos_spotlight_keeps_no_volume_for_the_images_the_tests_attach
      platform::macos::fsevents::tests::p5_walk_01_macos_no_log_on_an_image_gives_fsevents_disabled
      platform::macos::fsevents::tests::p5_walk_01_macos_a_remount_since_the_mark_voids_a_replay_below_the_root
      macos::p5_core_01_macos_a_volume_without_history_is_rescanned_whole
      p5_walk_02_linux_btrfs_subvolumes_are_boundaries_and_reflinks_share_extents
      p5_walk_02_linux_xfs_reflinks_share_extents
      p5_walk_02_linux_an_overlay_is_entered_and_confined_by_its_own_mount
      p5_walk_02_linux_foreign_filesystems_report_links_btime_and_case_as_they_are
      p5_walk_02_linux_a_squashfs_image_is_read_only
      p5_walk_02_linux_explain_clones_reports_shared_extents_on_reflinks
      p5_walk_02_linux_summary_lists_btrfs_subvolumes
      p5_walk_02_linux_clean_refuses_an_item_on_a_read_only_image
      p5_core_03_linux_a_subvolume_is_left_to_btrfs_subvolume_delete_and_a_mount_to_umount
      platform::posix::unlink::tests::p5_core_03_linux_a_mount_under_the_directory_is_never_crossed
      platform::posix::unlink::tests::p5_core_03_linux_a_subvolume_under_the_directory_is_told_from_a_mount
      platform::posix::unlink::tests::p5_test_08b_linux_a_directory_bound_on_itself_is_never_entered
      platform::posix::unlink::tests::p5_core_03_macos_a_mounted_image_under_the_directory_is_never_crossed
      p5_core_04_linux_a_folder_holding_a_mount_stays_out_of_the_trash
      clean::tests::p5_test_08b_linux_a_mount_made_in_a_folder_after_its_plan_keeps_it_out_of_the_trash
      clean::tests::p5_test_08b_linux_a_plans_walk_tells_of_a_mount_it_does_not_enter
      clean::p5_core_04_macos_a_folder_holding_a_mounted_image_stays_out_of_the_trash
      clean::tests::p5_core_04_macos_a_change_under_a_future_change_time_is_seen
      platform::macos::trash::tests::p5_core_06_macos_an_image_answers_by_code
      platform::macos::trash::tests::p5_sec_10_macos_the_trash_moves_nothing_through_a_parent_swapped_for_a_symlink
      platform::macos::trash::tests::p5_sec_10_macos_a_parent_swapped_during_the_move_leads_it_nowhere
      platform::macos::trash::tests::p5_sec_10_macos_an_entry_that_took_the_name_stays_in_the_trash
      platform::macos::trash::tests::p5_sec_10_macos_a_trash_replaced_after_the_move_takes_nothing_back
      platform::macos::trash::tests::p5_sec_10_macos_the_check_after_the_move_looks_for_the_planned_entry
      platform::macos::trash::tests::p5_sec_10_macos_the_name_by_id_is_compared_where_it_leads
      platform::macos::trash::tests::p5_sec_10_macos_a_move_that_cannot_be_checked_is_no_success
      platform::macos::trash::tests::p5_sec_10_macos_either_half_of_the_check_after_the_move_shows_the_item
      platform::macos::trash::tests::p5_sec_10_macos_a_volume_without_ids_keeps_its_items
      platform::macos::trash::tests::p5_sec_10_macos_a_name_by_id_that_leads_nowhere_is_never_replaced_by_the_path
      platform::macos::trash::tests::p5_sec_10_macos_a_path_too_long_for_the_trash_is_said_so
      platform::macos::trash::tests::p5_sec_10_macos_each_kind_of_entry_moves_as_itself
      platform::macos::trash::tests::p5_sec_10_macos_a_volume_mounted_in_the_item_is_found_wherever_its_path_leads
      platform::macos::trash::tests::p5_sec_10_macos_an_image_is_no_providers_folder
      platform::macos::trash::tests::p5_sec_10_macos_no_trash_off_the_homes_volume_moves_as_before
      platform::macos::trash::tests::p5_sec_10_macos_the_homes_volume_is_the_one_of_the_home_the_user_database_records
      platform::macos::trash::tests::p5_sec_10_macos_a_home_that_is_a_link_keeps_the_items_of_its_volume
      clean::tests::p5_sec_10_macos_a_plan_finds_a_mount_in_the_item_it_read_not_where_its_path_leads
      clean::tests::p5_sec_10_macos_the_mount_guard_names_the_item_alone_under_a_tool_call
      clean::tests::p5_walk_19_macos_a_hard_linked_folder_is_refused
      p5_sec_10_macos_an_item_on_a_volume_without_ids_is_left_to_finder
      p5_cli_02_macos_a_scan_of_slash_names_the_data_volume_below_private
      p5_walk_06_linux_an_untriggered_automount_is_not_entered
      p5_walk_06_linux_a_systemd_automount_is_not_triggered
      p5_walk_06_linux_a_skipped_automount_point_counts_in_mounts_excluded
      p5_walk_13_linux_the_fallback_leaves_an_automount_point_untriggered
      platform::linux::tests::mid_walk::p5_walk_13_linux_a_mount_made_before_its_parent_is_listed_is_a_crossing
      platform::linux::tests::one_table::p5_walk_20_a_checked_walk_reads_the_mount_table_once
      platform::linux::tests::one_table::p5_walk_20_a_mount_in_the_place_of_another_is_read_again
      platform::linux::tests::one_table::p5_walk_20_a_mount_below_a_renamed_folder_is_found_where_it_is
      p5_walk_20_linux_a_mount_below_a_renamed_folder_is_left_out_where_it_is
      platform::linux::tests::mid_walk::p5_walk_21_linux_a_mount_on_the_id_of_one_unmounted_is_left_out_for_what_it_is
      platform::linux::tests::mid_walk::p5_walk_21_linux_a_mount_on_the_id_of_one_unmounted_is_entered_for_what_it_is
      platform::linux::tests::mid_walk::p5_walk_21_linux_a_mount_gone_since_its_listing_answers_for_no_other
      platform::linux::tests::mid_walk::p5_walk_21_linux_a_mount_made_after_another_was_read_is_read_for_itself
      platform::linux::tests::mid_walk::p5_walk_21_linux_links_into_one_mount_read_the_mount_table_as_one_does
      platform::linux::tests::mid_walk::p5_walk_21_linux_a_mount_in_the_place_of_another_is_read_by_path_for_what_it_is
      p5_sec_12_linux_a_mount_after_the_listing_is_not_read
      p5_sec_12_linux_a_followed_link_is_classified_and_measured_by_its_target
      p5_sec_12_linux_an_autofs_mount_entered_reads_what_it_mounts
      p5_sec_12_linux_filesystems_whose_inode_numbers_change_are_read_whole
      p5_core_10_linux_an_overlays_files_go_to_its_trash_and_its_mounts_stay
      platform::linux::trash::tests::mounted::p5_walk_11_linux_an_item_on_a_mount_goes_to_the_trash_at_its_top_held_from_the_walk
      p5_mcp_03_linux_trash_unavailable_through_the_tool_names_no_flag
      platform::posix::unlink::tests::p5_core_10_linux_a_bound_file_is_a_mount_point_and_an_overlays_file_is_not
      p5_sec_06_a_release_build_ignores_the_test_variables
      p5_sec_22b_the_release_binary_imports_no_network_socket_or_resolver_call
      p5_core_14_timeout_1_holds_for_a_row_that_takes_long_in_a_release_build
      p5_test_01_macos_fat_and_hfs_images_are_foreign_with_their_own_case_and_links
      p5_test_01_macos_iso_9660_and_udf_images_are_read_only
      p5_test_01_macos_devfs_is_never_entered_and_autofs_only_listed
      p5_test_01_linux_kernel_filesystems_are_listed_and_never_entered
      p5_test_01_linux_ramfs_and_devtmpfs_are_entered_as_memory
      p5_test_01_linux_fuse_is_network_and_fuse_on_a_block_device_foreign
      p5_test_01_linux_iso_9660_and_erofs_images_are_read_only
      p5_test_01_linux_f2fs_is_local_with_links_and_btime_as_statx_reports
      p5_test_01_linux_hfsplus_is_foreign_with_links_and_case_unknown
      rescan::incremental::tests::mounts::linux::p5_core_20_linux_a_volume_mounted_below_the_root_is_read
      rescan::incremental::tests::mounts::linux::p5_core_20_linux_a_volume_the_scan_did_not_enter_is_read_where_it_was_unmounted
      rescan::incremental::tests::mounts::linux::p5_core_20_linux_a_bind_mount_gone_from_below_the_root_is_read_where_it_was
      p5_cli_11_linux_a_root_through_a_bind_mount_checks_fresh
      p5_core_21_macos_stale_atime_never_lists_a_file_read_since_its_change
      p5_core_21_linux_relatime_and_strict_mounts_answer_as_before
      tests::p5_test_01_macos_an_image_left_attached_in_a_test_directory_is_kept
    )
    # The FSEvents equality tests, from a debug build (above); macOS only.
    debug_tests=(
      macos::p5_core_01_macos_an_incremental_rescan_equals_a_full_scan_of_the_fixture_tree
      macos::p5_core_11_macos_an_incremental_rescan_equals_a_full_scan_with_a_file_held_open
      macos::p5_core_20_macos_a_directory_renamed_away_and_back_is_read_again
      macos::p5_core_20_macos_a_volume_mounted_below_the_root_is_read
      macos::p5_core_20_macos_a_volume_the_scan_did_not_enter_is_read_where_it_was_detached
    )
    cargo_test() { DUSCOPE_TEST_PLATFORM=1 cargo test --release --workspace --locked "$@"; }
    debug_test() { DUSCOPE_TEST_PLATFORM=1 cargo test -p duscope --test incremental --locked "$@"; }
    # Each platform builds its own share of the lists: fifty-six in release and five in debug
    # on macOS, fifty-nine in release on Linux. A renamed test must not drop out unnoticed. A
    # build that fails says so (cargo's errors are above), not that the tests were not found.
    case "$(uname -s)" in
      Darwin) expected=56 debug_expected=5 ;;
      *) expected=59 debug_expected=0 ;;
    esac
    listed=$(cargo_test --quiet -- --ignored --exact --list "${tests[@]}") \
      || { echo "platform-tests: the tests did not build" >&2; exit 1; }
    found=$(grep -c ': test$' <<<"$listed" || true)
    [[ $found -eq $expected ]] || { echo "platform-tests: $found of this platform's $expected tests found; update the list" >&2; exit 1; }
    if [[ $debug_expected -gt 0 ]]; then
      listed=$(debug_test --quiet -- --ignored --exact --list "${debug_tests[@]}") \
        || { echo "platform-tests: the debug tests did not build" >&2; exit 1; }
      found=$(grep -c ': test$' <<<"$listed" || true)
      [[ $found -eq $debug_expected ]] || { echo "platform-tests: $found of this platform's $debug_expected debug tests found; update the list" >&2; exit 1; }
    fi
    cargo_test -- --ignored --exact "${tests[@]}"
    if [[ $debug_expected -gt 0 ]]; then
      debug_test -- --ignored --exact "${debug_tests[@]}"
    fi

# The ignored tests that race a change of the tree, an entry swapped for a symbolic link or
# exchanged with one, against a clean plan, an MCP tool call, a write, a move to the Trash or
# a walk, thousands of times each, and fail on any answer the change led astray. The
# deterministic tests stage one interleaving each; these look for the rest, so they run in
# release, at the speed the races are meant for. A race loop joins them only when it is
# listed; the two macOS loops attach a disk image and take the platform flag, the walk's
# takes its own. None needs root.
# The race loops, in release (nightly-fuzz.yml's stress job)
stress:
    #!/usr/bin/env bash
    set -euo pipefail
    tests=(
      clean::tests::p5_sec_07_stress_no_plan_differs_with_where_its_path_leads
      p5_sec_07_stress_no_reply_names_or_measures_the_tree_outside_the_roots
      p5_sec_09_a_link_swapped_between_a_fifo_and_a_file_is_never_written_through
      platform::macos::trash::tests::p5_sec_10_stress_no_move_is_led_elsewhere
      platform::macos::trash::tests::p5_sec_10_stress_a_folder_above_exchanged_is_no_volume_without_ids
      p5_sec_12_a_wide_walk_past_its_kept_descriptors_reads_only_what_it_listed
    )
    # Every loop runs when one fails (--no-fail-fast), so a night's log holds each one's answer.
    stress() {
      DUSCOPE_TEST_PLATFORM=1 DUSCOPE_TEST_STRESS=1 cargo test --release --locked --no-fail-fast \
        -p duscope-core -p duscope-walk -p duscope \
        --lib --test roots_race --test planted_links --test stress "$@"
    }
    # Six on macOS, four on Linux, which builds no macOS loop. A renamed loop must not drop
    # out unnoticed.
    case "$(uname -s)" in
      Darwin) expected=6 ;;
      *) expected=4 ;;
    esac
    listed=$(stress --quiet -- --ignored --exact --list "${tests[@]}") \
      || { echo "stress: the tests did not build" >&2; exit 1; }
    found=$(grep -c ': test$' <<<"$listed" || true)
    [[ $found -eq $expected ]] || { echo "stress: $found of this platform's $expected race loops found; update the list" >&2; exit 1; }
    stress -- --ignored --exact --nocapture "${tests[@]}"

# The index round trip's deeper run (the verify-index-roundtrip skill): its tests in `just
# check`, then the three it ignores, which save 1,500 generated scans of up to 120 entries,
# every tree of up to five, and a chain of 300 directories with 600 files at its end, and read
# each back through every way the verbs read an index. In
# debug, as `just check` builds them. A deeper test runs only when it is listed, and a renamed
# one must not drop out unnoticed.
verify-index:
    #!/usr/bin/env bash
    set -euo pipefail
    tests=(
      index::roundtrip::p5_test_11_deeper_a_saved_index_reads_back_as_the_scan_that_wrote_it
      index::roundtrip::p5_test_11_deeper_every_tree_of_up_to_five_entries_reads_back
      index::roundtrip::p5_test_11_deeper_deep_and_wide_trees_read_back
    )
    run() { cargo test --locked -p duscope-core --lib "$@"; }
    listed=$(run --quiet -- --ignored --exact --list "${tests[@]}") \
      || { echo "verify-index: the tests did not build" >&2; exit 1; }
    found=$(grep -c ': test$' <<<"$listed" || true)
    [[ $found -eq ${#tests[@]} ]] || { echo "verify-index: $found of the ${#tests[@]} deeper tests found; update the list" >&2; exit 1; }
    run -- index::roundtrip::p5_test_11_
    run -- --ignored --exact "${tests[@]}"

fmt:
    cargo fmt --all --check

clippy:
    cargo clippy --workspace --all-targets -- -D clippy::all

# Run one fuzz target for `seconds` (60: CI's fuzz-smoke; nightly-fuzz.yml runs 600) on the
# pinned nightly. The corpus grows in fuzz/corpus/<target>/ from the seed-* files committed
# there, and a crash lands in fuzz/artifacts/<target>/; git ignores what a run adds to either.
# An input slower than 30 s fails the run.
fuzz target seconds="60":
    cd fuzz && cargo +{{fuzz_toolchain}} fuzz run {{target}} -- -max_total_time={{seconds}} -timeout=30

# cargo deny over the given checks; the bans leave dev-dependencies out (deny.toml says why)
deny *checks="licenses bans sources":
    #!/usr/bin/env bash
    set -euo pipefail
    full=()
    bans=false
    for check in {{checks}}; do
      if [[ $check == bans ]]; then bans=true; else full+=("$check"); fi
    done
    if (( ${#full[@]} )); then cargo deny check "${full[@]}"; fi
    if $bans; then cargo deny --exclude-dev check bans; fi

test:
    cargo test --workspace

# The locale leg on macOS (CI's `checks` job runs it under TZ=America/Los_Angeles and
# LC_ALL=fr_FR.UTF-8; DEV-141): every test but the fixture tree's timed rebuild
# (P0-TEST-01), which reads no locale and takes about a minute and a half on a macOS
# runner. The same packages as `just test`: selecting fewer would resolve other features
# and build the tests again.
test-locale:
    cargo test --workspace -- --skip p0_test_01_tree_builds_and_reports_its_time --skip p0_test_01_rebuild_lists_identically

# The `pixels` feature on its toolchain (CI's `pixels` job): clippy over duscope-treemap, the
# one crate with code behind the feature; clippy over the PTY tests built with it, which
# compile pixels.rs, for the screen reads clippy.toml disallows alone; the binary built with
# it; the feature's tests, which run the probe against mocked terminals (Kitty graphics,
# Sixel, iTerm2, none, silent); and the symbol test, on the binary the feature's code is
# built into
pixels:
    cargo +{{pixels_toolchain}} clippy --locked -p duscope-treemap --features pixels --all-targets --no-deps -- -D clippy::all
    cargo +{{pixels_toolchain}} clippy --locked -p duscope --features pixels --test pty --no-deps -- -A clippy::all -A clippy::pedantic -D clippy::disallowed_methods
    cargo +{{pixels_toolchain}} build --locked -p duscope --features pixels
    cargo +{{pixels_toolchain}} test --locked -p duscope-treemap --features pixels -- p4_tui_07_
    cargo +{{pixels_toolchain}} test --locked -p duscope --features pixels --test pixels --test pty --test symbols -- p4_tui_07_ p4_tui_03_ p5_sec_22a_the_binary_imports_

# The tests of one package: `just test-pkg P2-QRY-06` runs the tests named p2_qry_06_*
test-pkg id:
    #!/usr/bin/env bash
    set -euo pipefail
    filter={{quote(replace(lowercase(id), "-", "_") + "_")}}
    count=$(cargo test --workspace --quiet -- --list "$filter" | grep -c ': test$' || true)
    [[ $count -gt 0 ]] || { echo "test-pkg: no test named ${filter}*" >&2; exit 1; }
    cargo test --workspace -- "$filter"

# The tests of one crate: `just test-crate duscope-core`
test-crate crate:
    cargo test -p {{crate}}

# cargo-mutants changes each line a change adds or edits in a tracked Rust file (the working
# tree against its merge base with `base`), one mutant at a time, and runs the tests of the
# mutated file's package on it. Debug builds, as `just check` tests, each in a copy of the
# tree under TMPDIR without the files git ignores and in the copy's own target directory,
# whatever CARGO_TARGET_DIR says. `args` go to cargo mutants (`just mutants main
# --test-workspace=true` runs every package's tests). Not in `just check`, no CI job: a run
# takes minutes to hours with the size of the change.
# Mutation testing of a change: prints the mutants no test caught, and fails on any
mutants base="main" *args:
    #!/usr/bin/env bash
    set -euo pipefail
    for arg in {{args}}; do
      case $arg in
        *--release*|*--profile*) echo "mutants: debug builds only, as \`just check\` tests: $arg" >&2; exit 1 ;;
      esac
    done
    out=target/mutants
    mkdir -p "$out"
    git diff "$(git merge-base {{quote(base)}} HEAD)" -- '*.rs' > "$out/change.diff"
    [[ -s $out/change.diff ]] || { echo "mutants: no tracked Rust file changed since {{base}}" >&2; exit 1; }
    # A run that makes no mutant writes no list, so the last run's goes first.
    rm -rf "$out/mutants.out"
    rc=0
    env -u CARGO_TARGET_DIR -u CARGO_BUILD_TARGET_DIR \
      cargo mutants --in-diff "$out/change.diff" --gitignore=true --output "$out" {{args}} || rc=$?
    if [[ -s $out/mutants.out/missed.txt ]]; then
      echo "mutants: no test caught these mutants of the change:"
      cat "$out/mutants.out/missed.txt"
    fi
    exit "$rc"

# rustdoc for the workspace with warnings denied
docs:
    RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps

# Release build, the stripped binary size against the budget, and no test knob named in the binary; a target (x86_64-unknown-linux-musl) builds that one
size target="":
    #!/usr/bin/env bash
    set -euo pipefail
    target={{quote(target)}}
    # The binary this build wrote: under the target directory cargo builds into, wherever
    # CARGO_TARGET_DIR, CARGO_BUILD_TARGET_DIR or a cargo config's build.target-dir puts it.
    dir=$(cargo metadata --format-version 1 --no-deps | jq -r .target_directory)
    if [[ -n $target ]]; then
      cargo build --release --locked -p duscope --target "$target"
      binary=$dir/$target/release/duscope
    else
      cargo build --release --locked -p duscope
      binary=$dir/release/duscope
    fi
    bytes=$(wc -c < "$binary" | tr -d ' ')
    awk -v b="$bytes" -v l={{size_budget}} 'BEGIN { printf "duscope: %d bytes stripped, %.2f MB of the %.2f MB budget\n", b, b / 1e6, l / 1e6 }'
    (( bytes <= {{size_budget}} )) || { echo "size: over budget" >&2; exit 1; }
    # A test knob (DUSCOPE_TEST_*) is read in a debug build alone. Its name in the release
    # binary means a read of it, or a message that names it, was compiled in: with
    # `cfg!(debug_assertions)` first (`cfg!(debug_assertions) && std::env::var_os(…)`), the
    # release build drops the name with the code.
    knobs=$(LC_ALL=C grep -aoE 'DUSCOPE_TEST_[[:upper:][:digit:]_]+' "$binary" | sort -u | tr '\n' ' ' || true)
    if [[ -n $knobs ]]; then
      echo "size: the release binary names the test knobs ${knobs% }: read each in a debug build alone, behind cfg!(debug_assertions) before the variable is read, so the release build drops its name" >&2
      exit 1
    fi

# The reproducible release build CI's repro job compares; prints the binary's SHA-256
repro target_dir="target/repro":
    #!/usr/bin/env bash
    set -euo pipefail
    env_lines=$('{{just_executable()}}' --justfile '{{justfile()}}' repro-env '{{target_dir}}')
    while IFS= read -r line; do export "$line"; done <<< "$env_lines"
    cargo build --release --locked -p duscope --target-dir '{{target_dir}}'
    if command -v sha256sum >/dev/null; then sha256sum '{{target_dir}}/release/duscope'; else shasum -a 256 '{{target_dir}}/release/duscope'; fi

# The binary of a release archive, built as release.yml's cargo-dist builds it under the
# repro environment: what cargo-dist 0.33.1 runs (its build/cargo.rs, with precise-builds),
# `cargo auditable build --profile dist --target <target> --package duscope`, and for a musl
# target the two flags it adds after the environment's RUSTFLAGS. `repro` cannot equal an
# archive's binary: another profile and target, and no dependency list embedded. The default
# target directory is release.yml's. Made twice at a tag on the release's runner image, the
# build equals the archive's binary (docs/RELEASING.md).
# The release archive's binary for `target`, as release.yml builds it; prints its SHA-256
repro-dist target target_dir="target":
    #!/usr/bin/env bash
    set -euo pipefail
    env_lines=$('{{just_executable()}}' --justfile '{{justfile()}}' repro-env '{{target_dir}}')
    while IFS= read -r line; do export "$line"; done <<< "$env_lines"
    target={{quote(target)}}
    if [[ $target == *-musl ]]; then
      RUSTFLAGS+=" -Ctarget-feature=+crt-static -Clink-self-contained=yes"
    fi
    if ! where=$('{{just_executable()}}' --justfile '{{justfile()}}' auditable-path check 2>&1); then
      echo "repro-dist: $where; this build will not equal a release archive's binary" >&2
    fi
    cargo auditable build --profile dist --locked --target "$target" --package duscope --target-dir '{{target_dir}}'
    binary='{{target_dir}}'/"$target"/dist/duscope
    if command -v sha256sum >/dev/null; then sha256sum "$binary"; else shasum -a 256 "$binary"; fi

# cargo-auditable at the path release.yml's builds run it from, cargo_auditable_dir: `move` puts
# there the copy cargo would run (the one `just setup` installed), with sudo when the directory
# needs it, and takes it out of $CARGO_HOME/bin, which cargo searches first when PATH does not
# name it; `check` fails unless cargo would run that path's copy. The directory then goes on PATH before any
# other copy (docs/RELEASING.md).
# Put cargo-auditable where release.yml runs it from (`move`), or check that cargo runs it from there
auditable-path mode="move":
    #!/usr/bin/env bash
    set -euo pipefail
    mode={{quote(mode)}}
    want={{quote(cargo_auditable_dir)}}/cargo-auditable
    cargo_bin="${CARGO_HOME:-$HOME/.cargo}/bin"
    # The copy `cargo auditable` runs, found as cargo finds a subcommand: along PATH, after
    # $CARGO_HOME/bin when PATH does not name that directory.
    runs() {
      local dir dirs named=""
      IFS=: read -ra dirs <<< "$PATH"
      for dir in "${dirs[@]}"; do
        [[ ${dir%/} != "${cargo_bin%/}" ]] || named=1
      done
      [[ -n $named ]] || dirs=("$cargo_bin" "${dirs[@]}")
      for dir in "${dirs[@]}"; do
        if [[ -n $dir && -f $dir/cargo-auditable && -x $dir/cargo-auditable ]]; then
          echo "$dir/cargo-auditable"; return
        fi
      done
      return 1
    }
    case $mode in
      check)
        found=$(runs) || { echo "cargo-auditable is not installed (just setup)" >&2; exit 1; }
        [[ $found == "$want" ]] || { echo "cargo-auditable runs from $found, not $want (just auditable-path)" >&2; exit 1; }
        echo "cargo-auditable runs from $want" ;;
      move)
        found=$(runs) || { echo "auditable-path: install cargo-auditable {{cargo_auditable_version}} first (just setup)" >&2; exit 1; }
        if [[ $found != "$want" ]]; then
          sudo=""; [[ -w $(dirname "$want") || $(id -u) -eq 0 ]] || sudo=sudo
          $sudo mkdir -p "$(dirname "$want")"
          $sudo cp -L "$found" "$want"
          $sudo chmod 755 "$want"
          echo "cargo-auditable installed at $want (copied from $found)"
          if [[ $found == "$cargo_bin/cargo-auditable" ]]; then
            rm "$found"
          fi
        fi
        [[ ":$PATH:" == *":$(dirname "$want"):"* ]] || echo "auditable-path: put $(dirname "$want") on PATH, before any other copy of cargo-auditable" >&2 ;;
      *) echo "auditable-path: mode is move or check, not $mode" >&2; exit 1 ;;
    esac

# The environment of the reproducible build as KEY=value lines: repro builds under it, and release.yml's cargo-dist builds too
repro-env target_dir="target/repro":
    #!/usr/bin/env bash
    set -euo pipefail
    # Cargo splits RUSTFLAGS on whitespace, so the remapped paths cannot hold any.
    for dir in '{{justfile_directory()}}' "${CARGO_HOME:-$HOME/.cargo}" '{{target_dir}}'; do
      if [[ $dir == *[[:space:]]* ]]; then
        echo "repro: '$dir' contains whitespace, which RUSTFLAGS cannot carry; use a path without any" >&2
        exit 1
      fi
    done
    echo "SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct)}"
    echo "CARGO_INCREMENTAL=0"
    rustflags="--remap-path-prefix={{justfile_directory()}}=/duscope --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
    if [[ $(uname -s) == Darwin ]]; then
      # ld64 records each object file's absolute path in the binary (its UUID survives
      # stripping), so drop the target directory from those paths.
      mkdir -p '{{target_dir}}'
      rustflags+=" -C link-arg=-Wl,-oso_prefix,$(cd '{{target_dir}}' && pwd -P)/"
    fi
    echo "RUSTFLAGS=$rustflags"

# Build the reference fixture tree under target/fixtures.noindex (`--force` rebuilds) and print the manifest hash
fixtures *args:
    cargo run --quiet --locked -p mktree -- {{args}}

# Regenerate this platform's golden files after an intended output change, then list what changed (duscope/tests/golden/README.md); arguments filter the tests
golden *args:
    #!/usr/bin/env bash
    set -euo pipefail
    DUSCOPE_TEST_UPDATE_GOLDEN=1 cargo test --workspace -- {{args}}
    git status --short -- duscope/tests/golden

# Run the hyperfine harness on the seeded trees (bench/README.md); no arguments: T1, du and diskus, warm
bench *args:
    bench/run.sh {{args}}

# Build the .deb package of a musl target (default: this machine's) into target/debian/ (P1-PKG-01; Linux); `binary`: a musl binary to package instead of building one; `assets`: `reuse` packages the man page and completions already in target/deb-assets/
deb target="" binary="" assets="write":
    #!/usr/bin/env bash
    set -euo pipefail
    [[ $(uname -s) == Linux ]] || { echo "deb: builds on Linux (musl-tools and the musl target installed)" >&2; exit 1; }
    target={{quote(target)}}
    [[ -n $target ]] || target="$(uname -m | sed 's/^arm64$/aarch64/')-unknown-linux-musl"
    case $target in x86_64-*) arch=amd64 ;; aarch64-*) arch=arm64 ;; *) echo "deb: no Debian architecture for $target" >&2; exit 1 ;; esac
    mode={{quote(assets)}}
    [[ $mode == write || $mode == reuse ]] || { echo "deb: assets is write or reuse, not $mode" >&2; exit 1; }
    # The man page and completions, from a host build of the same commit. Only
    # release.yml, whose deb-assets job wrote them for both packages, reuses them.
    assets=target/deb-assets
    case $mode in
      write)
        cargo build --release --locked -p duscope
        mkdir -p "$assets"
        target/release/duscope man > "$assets/duscope.1"
        target/release/duscope completions bash > "$assets/duscope.bash"
        target/release/duscope completions zsh > "$assets/_duscope"
        target/release/duscope completions fish > "$assets/duscope.fish" ;;
      reuse)
        for file in duscope.1 duscope.bash _duscope duscope.fish; do
          [[ -s $assets/$file ]] || { echo "deb: $assets/$file is missing; leave out \`reuse\` to write it" >&2; exit 1; }
        done ;;
    esac
    # cargo-deb packages target/<target>/release/duscope. release.yml passes the
    # binary cargo-dist built for the release archive; otherwise build one the
    # same way, with cargo-auditable embedding the dependency list.
    binary={{quote(binary)}}
    packaged="target/$target/release/duscope"
    if [[ -z $binary ]]; then
      cargo auditable build --release --locked -p duscope --target "$target"
    elif [[ $binary != "$packaged" ]]; then
      mkdir -p "target/$target/release"
      cp "$binary" "$packaged"
      chmod 755 "$packaged"
    fi
    debian/changelog.sh
    # The package is version X.Y.Z-1 in a file named duscope_X.Y.Z_<arch>.deb; a
    # pre-release X.Y.Z-rc.1 becomes X.Y.Z~rc.1, which dpkg sorts before X.Y.Z,
    # as debian/changelog.sh writes it.
    version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1 | sed 's/-/~/')
    deb="target/debian/duscope_${version}_${arch}.deb"
    mkdir -p target/debian
    cargo deb --locked -p duscope --target "$target" --no-build --no-strip --deb-version "$version-1" --output "$deb"
    ls "$deb"
