use std::sync::Arc;
use std::time::{Duration, Instant};
use uninformer_model::{
    CapabilitySet, FieldState, ProcessKey, ProcessRecord, ProcessState, ProcessTable,
};
use uninformer_ui::ProcessTableDelegate;

fn record(pid: u32, ppid: u32, name: &str, cpu: f32, threads: u32) -> ProcessRecord {
    ProcessRecord {
        key: ProcessKey { pid, start: 1 },
        ppid,
        ppid_valid: true,
        name: name.to_string(),
        exe: FieldState::Unavailable("test".into()),
        cmdline: FieldState::Unavailable("test".into()),
        cwd: FieldState::Unavailable("test".into()),
        bundle_id: FieldState::Unavailable("test".into()),
        launchd_label: FieldState::Unavailable("test".into()),
        systemd_unit: FieldState::Unavailable("test".into()),
        user: "tester".into(),
        uid: 501,
        state: ProcessState::Running,
        cpu_percent: cpu,
        cpu_time_ns: 1,
        memory_bytes: 1024,
        threads,
        disk_read_bps: 0.0,
        disk_write_bps: 0.0,
        io_read_bytes: 0,
        io_write_bytes: 0,
        net_rx_bps: FieldState::Unavailable("test".into()),
        net_tx_bps: FieldState::Unavailable("test".into()),
        handles: FieldState::Unavailable("test".into()),
        ports: FieldState::Unavailable("test".into()),
        energy_nj: FieldState::Unavailable("test".into()),
        gpu_percent: FieldState::Unavailable("test".into()),
        signature: FieldState::Unavailable("test".into()),
        arch: FieldState::Unavailable("test".into()),
        start_time_secs: 1,
    }
}

fn table(rows: Vec<ProcessRecord>) -> ProcessTable {
    ProcessTable {
        generation: 1,
        sampled_at: Instant::now(),
        sample_cost: Duration::ZERO,
        rows,
    }
}

fn delegate(rows: Vec<ProcessRecord>) -> ProcessTableDelegate {
    ProcessTableDelegate::new(table(rows), Arc::new(CapabilitySet::default()))
}

#[test]
fn filter_matches_name_pid_user_state_and_command() {
    let mut view = delegate(vec![
        record(10, 1, "cmux", 4.0, 9),
        record(20, 10, "cmux-helper", 1.0, 2),
        record(30, 1, "Finder", 0.0, 5),
    ]);
    view.set_filter("cmux".into());
    assert_eq!(view.visible_len(), 2);
    view.set_filter("finder".into());
    assert_eq!(view.visible_len(), 1);
    assert_eq!(view.key_at(0).unwrap().pid, 30);
    view.set_filter("tester".into());
    assert_eq!(view.visible_len(), 3);
    view.set_filter("Running".into());
    assert_eq!(view.visible_len(), 3);
}

#[test]
fn tree_children_collapse_and_default_cpu_sort() {
    let mut view = delegate(vec![
        record(10, 1, "parent", 5.0, 2),
        record(11, 10, "child", 1.0, 1),
        record(20, 1, "other", 2.0, 1),
    ]);
    assert_eq!(view.key_at(0).unwrap().pid, 10);
    assert_eq!(view.key_at(1).unwrap().pid, 11);
    assert_eq!(view.record_at(1).unwrap().ppid, 10);
    view.toggle_key(ProcessKey { pid: 10, start: 1 });
    assert_eq!(view.visible_len(), 2);
    assert_eq!(view.key_at(0).unwrap().pid, 10);
    assert_eq!(view.key_at(1).unwrap().pid, 20);
}

#[test]
fn sorting_toggles_column_and_direction() {
    let mut view = delegate(vec![
        record(10, 1, "a", 1.0, 3),
        record(20, 1, "b", 9.0, 1),
    ]);
    assert_eq!(view.key_at(0).unwrap().pid, 20);
    view.set_sort("cpu", false);
    assert_eq!(view.key_at(0).unwrap().pid, 10);
    view.set_sort("cpu", true);
    assert_eq!(view.key_at(0).unwrap().pid, 20);
    view.set_sort("threads", true);
    assert_eq!(view.key_at(0).unwrap().pid, 10);
}
