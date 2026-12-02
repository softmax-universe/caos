use super::tools::read_root_result;
use std::{fs, path::Path};

#[test]
fn uniform_reader_result_and_writer_guards() {
    let dir = std::env::temp_dir().join(format!("result-abi-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let read = |p: &Path, writer| read_root_result(p, writer, |_| Ok(()));
    fs::write(dir.join("stdout"), "a log says FAILED, not a verdict\n").unwrap();
    assert!(!read(&dir, false).unwrap().failed);
    fs::write(dir.join("failed"), "").unwrap();
    assert!(read(&dir, false).unwrap().failed);
    // Even a failed reader cannot propose a write.
    fs::write(dir.join("root"), "content").unwrap();
    assert!(read(&dir, false).is_err());
    fs::remove_file(dir.join("root")).unwrap();
    fs::remove_file(dir.join("failed")).unwrap();
    assert!(read(&dir, true).is_err());
    fs::write(dir.join("deleted"), "").unwrap();
    assert!(read(&dir, true).unwrap().deleted);
    fs::write(dir.join("root"), "content").unwrap();
    assert!(read(&dir, true).is_err());
    fs::remove_file(dir.join("stdout")).unwrap();
    fs::write(dir.join("report"), "legacy shape is not accepted").unwrap();
    assert!(read(&dir, false).is_err());
    assert!(read(&dir.join("report"), false).is_err());
    fs::remove_dir_all(dir).unwrap();
}
