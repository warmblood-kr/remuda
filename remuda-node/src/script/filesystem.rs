use crate::script::work::Capacity;
use mlua::{Lua, Table, UserData, UserDataMethods, Value};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};

const MAX_READERS: usize = 4;
const MAX_BYTES: usize = 1024 * 1024;
static READERS: Capacity = Capacity::new(MAX_READERS);

fn read_regular(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    let file = crate::platform::fs::open_regular_read(path)?;
    let mut out = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut out)?;
    if out.len() > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file exceeds the read limit",
        ));
    }
    Ok(out)
}

struct FileRead(Receiver<io::Result<Vec<u8>>>);

impl UserData for FileRead {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("poll", |lua, this, ()| {
            let result = match this.0.try_recv() {
                Ok(Ok(bytes)) => (true, Value::String(lua.create_string(bytes)?), None),
                Ok(Err(error)) => (true, Value::Nil, Some(error.to_string())),
                Err(TryRecvError::Empty) => (false, Value::Nil, None),
                Err(TryRecvError::Disconnected) => {
                    (true, Value::Nil, Some("file worker ended".into()))
                }
            };
            Ok(result)
        });
    }
}

pub(super) fn install(lua: &Lua, fs: &Table) -> mlua::Result<()> {
    fs.set(
        "read_regular_async",
        lua.create_function(|lua, (path, limit): (String, usize)| {
            let path = PathBuf::from(path);
            if !path.is_absolute() || !(1..=MAX_BYTES).contains(&limit) {
                return Err(mlua::Error::runtime(
                    "expected an absolute path and a file read limit from 1 to 1048576",
                ));
            }
            let receive = match READERS.run("remuda-file-read", move || read_regular(&path, limit))
            {
                Ok(receive) => receive,
                Err(error) => return Ok((Value::Nil, Some(error))),
            };
            Ok((
                Value::UserData(lua.create_userdata(FileRead(receive))?),
                None,
            ))
        })?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_file_reader_limits_regular_files_and_rejects_directories() {
        let root = std::env::temp_dir().join(format!("remuda-file-worker-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let file = root.join("body");
        std::fs::write(&file, b"hello").unwrap();
        let accepted = read_regular(&file, 5);
        let too_large = read_regular(&file, 4);
        let directory = read_regular(&root, 5);
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(accepted.unwrap(), b"hello");
        assert!(too_large.is_err());
        assert!(directory.is_err());
    }
}
