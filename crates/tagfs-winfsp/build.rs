fn main() {
    // WinFsp の DLL は遅延読み込みでしかつなげない
    #[cfg(windows)]
    winfsp::build::winfsp_link_delayload();
}
