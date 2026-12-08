//! `rvb` 二进制入口：解析与退出码全部在 `rvbench_cli::rvb` 里，这里只做转发。
fn main() -> ! {
    rvbench_cli::rvb::main()
}
