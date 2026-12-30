use broadcast_policy::{frame_valid, idle_timeout_ms, publish_processed, worker_needed};

#[test]
fn enabled_worker_requires_a_demand_source() {
    for mask in 0..16 {
        let flag = |bit| mask & bit != 0;
        assert_eq!(
            worker_needed(flag(1), flag(2), flag(4), flag(8)),
            flag(1) && (mask & 14 != 0)
        );
    }
}

#[test]
fn timeout_covers_every_wire_value() {
    for id in u8::MIN..=u8::MAX {
        let expected = [20_000, 1_000, u32::MAX]
            .get(usize::from(id))
            .copied()
            .unwrap_or(20_000);
        assert_eq!(idle_timeout_ms(id), expected);
    }
}

#[test]
fn frame_sizes_depend_on_effect() {
    for ms in [0, 1, 9, 10, 11, 19, 20, 21, 40, u32::MAX] {
        assert_eq!(frame_valid(true, ms), ms == 10);
        assert_eq!(frame_valid(false, ms), matches!(ms, 10 | 20));
    }
}

#[test]
fn publication_rejects_mismatches_in_both_directions() {
    for current in [0, 1, u64::MAX] {
        for result in [0, 1, u64::MAX] {
            assert_eq!(
                publish_processed(true, true, current, result),
                current == result
            );
            assert!(!publish_processed(true, false, current, result));
            assert!(!publish_processed(false, true, current, result));
            assert!(!publish_processed(false, false, current, result));
        }
    }
}

#[test]
fn prefill_is_bounded_even_for_invalid_intervals() {
    for frame in [0, 1, 480, 960, u32::MAX] {
        for gcd in [0, 1, 32, 480, 960, u32::MAX] {
            assert_eq!(
                broadcast_policy::priming_samples(frame, gcd),
                frame.saturating_sub(gcd)
            );
        }
    }
}

#[test]
fn studio_reserve_changes_at_twenty_milliseconds() {
    for q in [0, 128, 256, 480, 959, 960, 1024, u32::MAX] {
        assert!(!broadcast_policy::studio_reserve(false, q));
        assert_eq!(broadcast_policy::studio_reserve(true, q), q < 960);
    }
}

#[test]
fn queue_capacity_handles_rollover_and_full_slots() {
    for read in [0, 1, u32::MAX - 3, u32::MAX] {
        for pending in [0, 1, 3, 4, 5, u32::MAX] {
            let written = read.wrapping_add(pending);
            for capacity in [0, 1, 4, u32::MAX] {
                assert_eq!(
                    broadcast_policy::queue_has_space(written, read, capacity),
                    pending < capacity
                );
            }
        }
    }
}

#[test]
fn wait_only_for_pending_work_without_reserve() {
    for studio in [false, true] {
        for quantum in [0, 480, 959, 960, 1024, u32::MAX] {
            for (done, submitted) in [(0, 0), (1, 2), (u32::MAX, 0), (u32::MAX, u32::MAX)] {
                assert_eq!(
                    broadcast_policy::output_wait_required(studio, quantum, done, submitted),
                    (!studio || quantum >= 960) && done != submitted
                );
            }
        }
    }
}

#[test]
fn result_needed_only_for_a_shortfall() {
    use broadcast_policy::result_needed;
    assert!(!result_needed(0, 0, 480, 0));
    assert!(result_needed(0, 0, 480, 1));
    assert!(!result_needed(0, 128, 480, 128));
    assert!(result_needed(1, 31, 480, 512));
    assert!(!result_needed(1, 32, 480, 512));
    assert!(!result_needed(1, 33, 480, 512));
    assert!(result_needed(u32::MAX, 0, 0, 1));
    assert!(!result_needed(65_536, 0, 65_536, 1));
    assert!(!result_needed(1, 1, u32::MAX, 1));
    assert!(!result_needed(u32::MAX, u32::MAX, u32::MAX, u32::MAX));
}

#[test]
fn pending_target_includes_one_in_flight_across_rollover() {
    for done in [0_u32, 1, u32::MAX - 2, u32::MAX] {
        for distance in [0, 1, 4, 5, 6, u32::MAX] {
            for capacity in [0, 4, u32::MAX] {
                assert_eq!(
                    broadcast_policy::completion_pending(
                        done.wrapping_add(distance),
                        done,
                        capacity
                    ),
                    (1..=u64::from(capacity) + 1).contains(&u64::from(distance))
                );
            }
        }
    }
}

#[test]
fn workspace_tail_requires_an_exact_size() {
    use broadcast_policy::workspace_tail;
    for bytes in [847_708_160, 458_756_096, 480_542_720] {
        assert_eq!(workspace_tail(bytes), bytes - 64 * 1024 * 1024);
        assert_eq!(workspace_tail(bytes - 1), 0);
        assert_eq!(workspace_tail(bytes + 1), 0);
    }
    for bytes in [0, 1, 67_108_863, 67_108_864, 67_108_865, u64::MAX] {
        assert_eq!(workspace_tail(bytes), 0);
    }
}
