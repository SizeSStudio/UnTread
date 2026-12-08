fn main() {
    println!(
        "ut-node v{} (protocol v{}) — S0 skeleton",
        env!("CARGO_PKG_VERSION"),
        ut_protocol::PROTOCOL_VERSION
    );
}
