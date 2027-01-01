fn main() -> anyhow::Result<()> {
    gray_mcp::quiet_log();
    gray_mcp::bots::plugin::main()
}
