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
        pgid: ppid,
        session: 1,
        tty: FieldState::Unavailable("test".into()),
        name: name.to_string(),
        exe: FieldState::Unavailable("test".into()),
        cmdline: FieldState::Unavailable("test".into()),
        cwd: FieldState::Unavailable("test".into()),
        bundle_id: FieldState::Unavailable("test".into()),
        launchd_label: FieldState::Unavailable("test".into()),
        systemd_unit: FieldState::Unavailable("test".into()),
        user: "tester".into(),
        uid: 501,
        gid: 20,
        state: ProcessState::Running,
        cpu_percent: cpu,
        cpu_per_core_percent: cpu,
        cpu_unavailable: None,
        cpu_time_ns: 1,
        user_time_ns: 1,
        system_time_ns: 0,
        memory_bytes: 1024,
        memory_unavailable: None,
        resident_bytes: FieldState::Value(1024),
        peak_resident_bytes: FieldState::Unavailable("test".into()),
        private_peak_bytes: FieldState::Unavailable("test".into()),
        shared_bytes: FieldState::Unavailable("test".into()),
        io_read_ops: FieldState::Unavailable("test".into()),
        io_write_ops: FieldState::Unavailable("test".into()),
        io_other_ops: FieldState::Unavailable("test".into()),
        io_other_bytes: FieldState::Unavailable("test".into()),
        context_switches: FieldState::Unavailable("test".into()),
        cycles: FieldState::Unavailable("test".into()),
        description: FieldState::Unavailable("test".into()),
        version: FieldState::Unavailable("test".into()),
        company: FieldState::Unavailable("test".into()),
        file_modified_secs: FieldState::Unavailable("test".into()),
        file_size: FieldState::Unavailable("test".into()),
        elevated: FieldState::Value(false),
        mitigations: FieldState::Unavailable("test".into()),
        virtual_bytes: FieldState::Value(2048),
        private_bytes: FieldState::Value(1024),
        compressed_bytes: FieldState::Unavailable("test".into()),
        swap_bytes: FieldState::Value(0),
        faults: FieldState::Value(0),
        pageins: FieldState::Value(0),
        wakeups: FieldState::Value(0),
        priority: FieldState::Value(31),
        nice: FieldState::Value(0),
        qos: FieldState::Unavailable("test".into()),
        cgroup: FieldState::Unavailable("test".into()),
        container: FieldState::Unavailable("test".into()),
        threads,
        disk_read_bps: 0.0,
        disk_write_bps: 0.0,
        io_read_bytes: 0,
        io_write_bytes: 0,
        net_rx_bps: FieldState::Unavailable("test".into()),
        net_tx_bps: FieldState::Unavailable("test".into()),
        connections: FieldState::Unavailable("test".into()),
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

#[test]
fn header_sort_is_tri_state() {
    let mut view = delegate(vec![
        record(10, 1, "a", 1.0, 3),
        record(20, 1, "b", 9.0, 1),
    ]);
    let (sort, _) = view.cycle_sort("cpu");
    assert!(sort.is_none(), "clicking the active descending column clears the sort");
    let (sort, desc) = view.cycle_sort("cpu");
    assert_eq!(sort.as_deref(), Some("cpu"));
    assert!(!desc, "next cycle is ascending");
    let (sort, desc) = view.cycle_sort("cpu");
    assert_eq!(sort.as_deref(), Some("cpu"));
    assert!(desc, "next cycle is descending");
}

#[test]
fn flat_list_shows_children_and_persists_tree_mode() {
    let mut view = delegate(vec![
        record(10, 1, "parent", 5.0, 2),
        record(11, 10, "child", 1.0, 1),
        record(20, 1, "other", 2.0, 1),
    ]);
    view.set_tree_mode(false);
    assert_eq!(view.visible_len(), 3);
    for index in 0..view.visible_len() {
        assert_eq!(
            view.record_at(index).unwrap().key.pid,
            view.key_at(index).unwrap().pid
        );
    }
    view.collapse_all();
    assert_eq!(view.visible_len(), 3, "flat list ignores collapsed state");
    view.set_tree_mode(true);
    assert!(view.visible_len() < 3, "collapse_all collapses parents in tree mode");
    view.expand_all();
    assert_eq!(view.visible_len(), 3);
}
