fn main() {
    println!(
        "ut-kb v{} (built-in sources: {:?}) — Wave R2 skeleton",
        env!("CARGO_PKG_VERSION"),
        ut_kb::ingest::BUILTIN_ONLINE_SOURCES
    );
}
