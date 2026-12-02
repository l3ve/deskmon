use std::path::{Path, PathBuf};

const USER_PATH_REQUIRED: &str = "请提供完整的本地绝对路径或 ~/ 路径";

pub(super) fn resolve_path(
    path: &str,
    home_directory: Option<&Path>,
) -> Result<PathBuf, &'static str> {
    if path.is_empty() || path.chars().any(char::is_control) {
        return Err(USER_PATH_REQUIRED);
    }
    if let Some(relative) = path.strip_prefix("~/") {
        let home = home_directory.ok_or("无法定位用户主目录，请提供绝对路径")?;
        return Ok(home.join(relative.trim_start_matches('/')));
    }
    let path = Path::new(path);
    if !path.is_absolute() {
        return Err(USER_PATH_REQUIRED);
    }
    Ok(path.to_path_buf())
}
