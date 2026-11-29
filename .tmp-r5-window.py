# Widen final-state polling windows (CI testcontainers is slower than local)
p = 'services/iam-service/tests/bootstrap_test.rs'
s = open(p, encoding='utf-8').read()

# Pattern: the polling loop after cancel/panic in R5 tests (40 or 20 iterations of 500ms)
old_a = '''    let mut final_state = 0u8;
    if let Some(st) = state_slot.lock().await.as_ref() {
        for _ in 0..20 {
            final_state = st.load(Ordering::Acquire);
            if matches!(
                final_state,
                watchdog_state::COMPLETED | watchdog_state::KILLED | watchdog_state::TERMINATION_UNKNOWN
            ) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }
    assert!(
        matches!(final_state, watchdog_state::COMPLETED | watchdog_state::KILLED),
        "watchdog must reach a definitive outcome after finish-phase cancel, got {final_state}"
    );'''
new_a = '''    let mut final_state = 0u8;
    if let Some(st) = state_slot.lock().await.as_ref() {
        // KILL 最坏时长 = 3 轮 x (acquire 3s + exec 3s + confirm) ~= 20s
        // （CI testcontainers 慢于本地）——轮询窗口 30s。
        for _ in 0..60 {
            final_state = st.load(Ordering::Acquire);
            if matches!(
                final_state,
                watchdog_state::COMPLETED | watchdog_state::KILLED | watchdog_state::TERMINATION_UNKNOWN
            ) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }
    assert!(
        matches!(final_state, watchdog_state::COMPLETED | watchdog_state::KILLED),
        "watchdog must reach a definitive outcome after finish-phase cancel, got {final_state}"
    );'''
assert old_a in s, 'A window anchor missing'
s = s.replace(old_a, new_a)

old_b = '''            if matches!(
                final_state,
                watchdog_state::COMPLETED | watchdog_state::KILLED | watchdog_state::TERMINATION_UNKNOWN
            ) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }
    assert!(
        matches!(final_state, watchdog_state::COMPLETED | watchdog_state::KILLED),
        "watchdog must reach a definitive outcome after rollback-phase cancel, got {final_state}"
    );'''
new_b = '''            if matches!(
                final_state,
                watchdog_state::COMPLETED | watchdog_state::KILLED | watchdog_state::TERMINATION_UNKNOWN
            ) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }
    assert!(
        matches!(final_state, watchdog_state::COMPLETED | watchdog_state::KILLED),
        "watchdog must reach a definitive outcome after rollback-phase cancel, got {final_state}"
    );'''
assert old_b in s, 'B window anchor missing'
s = s.replace(old_b, new_b)
# B 的循环 20 -> 60（只改 rollback-phase 的计数：old_b 未含计数——用上下文改）
old_b2 = '''    let mut final_state = 0u8;
    if let Some(st) = state_slot.lock().await.as_ref() {
        for _ in 0..20 {
            final_state = st.load(Ordering::Acquire);
            if matches!(
                final_state,
                watchdog_state::COMPLETED | watchdog_state::KILLED | watchdog_state::TERMINATION_UNKNOWN
            ) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }
    assert!(
        matches!(final_state, watchdog_state::COMPLETED | watchdog_state::KILLED),
        "watchdog must reach a definitive outcome after rollback-phase cancel, got {final_state}"
    );'''
new_b2 = '''    let mut final_state = 0u8;
    if let Some(st) = state_slot.lock().await.as_ref() {
        for _ in 0..60 {
            final_state = st.load(Ordering::Acquire);
            if matches!(
                final_state,
                watchdog_state::COMPLETED | watchdog_state::KILLED | watchdog_state::TERMINATION_UNKNOWN
            ) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }
    assert!(
        matches!(final_state, watchdog_state::COMPLETED | watchdog_state::KILLED),
        "watchdog must reach a definitive outcome after rollback-phase cancel, got {final_state}"
    );'''
assert old_b2 in s, 'B count anchor missing'
s = s.replace(old_b2, new_b2)

# C (panic) 轮询 20 -> 60
old_c = '''    let mut final_state = 0u8;
    if let Some(st) = state_slot.lock().await.as_ref() {
        for _ in 0..20 {
            final_state = st.load(Ordering::Acquire);
            if matches!(
                final_state,
                watchdog_state::COMPLETED | watchdog_state::KILLED | watchdog_state::TERMINATION_UNKNOWN
            ) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }
    assert!(
        matches!(final_state, watchdog_state::COMPLETED | watchdog_state::KILLED),
        "watchdog must reach a definitive outcome, got {final_state}"
    );'''
new_c = '''    let mut final_state = 0u8;
    if let Some(st) = state_slot.lock().await.as_ref() {
        for _ in 0..60 {
            final_state = st.load(Ordering::Acquire);
            if matches!(
                final_state,
                watchdog_state::COMPLETED | watchdog_state::KILLED | watchdog_state::TERMINATION_UNKNOWN
            ) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }
    assert!(
        matches!(final_state, watchdog_state::COMPLETED | watchdog_state::KILLED),
        "watchdog must reach a definitive outcome, got {final_state}"
    );'''
assert old_c in s, 'C window anchor missing'
s = s.replace(old_c, new_c)

# D 迭代轮询 40 x 250ms -> 60 x 500ms
old_d = '''        let mut final_state = 0u8;
        if let Some(st) = state_slot.lock().await.as_ref() {
            for _ in 0..40 {
                final_state = st.load(Ordering::Acquire);
                if matches!(
                    final_state,
                    watchdog_state::COMPLETED | watchdog_state::KILLED | watchdog_state::TERMINATION_UNKNOWN
                ) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
        }'''
new_d = '''        let mut final_state = 0u8;
        if let Some(st) = state_slot.lock().await.as_ref() {
            for _ in 0..60 {
                final_state = st.load(Ordering::Acquire);
                if matches!(
                    final_state,
                    watchdog_state::COMPLETED | watchdog_state::KILLED | watchdog_state::TERMINATION_UNKNOWN
                ) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            }
        }'''
assert old_d in s, 'D window anchor missing'
s = s.replace(old_d, new_d)

open(p, 'w', encoding='utf-8', newline='').write(s)
print('all windows widened')
