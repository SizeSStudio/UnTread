fn main() {
    println!(
        "ut-node v{} (protocol v{}, ut-pty ring={} KiB) — Wave R5 skeleton",
        env!("CARGO_PKG_VERSION"),
        ut_protocol::PROTOCOL_VERSION,
        ut_node::pty::DEFAULT_REPLAY_RING_BYTES / 1024
    );
}
