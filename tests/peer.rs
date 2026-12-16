use esclusa::ipc;
use std::{
    os::unix::net::{UnixListener, UnixStream},
    process::Command,
};

#[test]
fn identify_child() {
    if let Some(path) = std::env::var_os("ESCLUSA_TEST_PEER") {
        let mut connection = UnixStream::connect(path).unwrap();
        assert_eq!(
            ipc::receive::<u32>(&mut connection).unwrap(),
            std::process::id()
        );
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peer");
    let listener = UnixListener::bind(&path).unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "identify_child"])
        .env("ESCLUSA_TEST_PEER", path)
        .spawn()
        .unwrap();
    let (mut socket, _) = listener.accept().unwrap();
    let pid = ipc::authenticate(&socket).unwrap();
    ipc::send(&mut socket, &pid).unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(pid, child.id());
}
