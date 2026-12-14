use super::Data;
use crate::platform::atomic_file::{self, Access};
use std::{fs, io::Write, path::Path};

pub(super) fn read(path: &Path) -> Result<Data, String> {
    match fs::read(path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).map_err(|error| format!("无法读取倒计时任务：{error}"))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Data::default()),
        Err(error) => Err(format!("无法读取倒计时任务：{error}")),
    }
}

pub(super) fn save(path: &Path, data: &Data) -> Result<(), String> {
    let bytes = serde_json::to_vec(data).map_err(|error| error.to_string())?;
    atomic_file::replace(path, Access::Private, |file| file.write_all(&bytes))
        .map_err(|error| format!("无法保存倒计时任务：{error}"))
}
