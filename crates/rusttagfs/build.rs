fn main() {
    // WinFsp の DLL は使うときに読み込む。入っていなくても、migrate と similar は動くようにするため
    #[cfg(windows)]
    winfsp::build::winfsp_link_delayload();
}
