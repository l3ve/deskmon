#[cfg(target_os = "macos")]
use security_framework::passwords::{
    delete_generic_password, generic_password, set_generic_password, PasswordOptions,
};

#[cfg(target_os = "macos")]
const ITEM_NOT_FOUND: i32 = -25300; // macOS errSecItemNotFound

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Item {
    pub(super) service: &'static str,
    pub(super) account: String,
}

#[cfg(target_os = "macos")]
pub(super) fn get(item: &Item, name: &str) -> Result<Option<String>, String> {
    match generic_password(PasswordOptions::new_generic_password(
        item.service,
        &item.account,
    )) {
        Ok(bytes) => {
            let invalid = || format!("钥匙串中的 {name} API Key 无效");
            let key = String::from_utf8(bytes).map_err(|_| invalid())?;
            let key = normalize(&key).ok_or_else(invalid)?;
            Ok(Some(key.to_owned()))
        }
        Err(error) if error.code() == ITEM_NOT_FOUND => Ok(None),
        Err(_) => Err(format!("无法从钥匙串读取 {name} API Key")),
    }
}

#[cfg(target_os = "macos")]
pub(super) fn save(item: &Item, name: &str, key: &str) -> Result<(), String> {
    let key = normalize(key).ok_or_else(|| format!("请输入有效的 {name} API Key"))?;
    set_generic_password(item.service, &item.account, key.as_bytes())
        .map_err(|_| format!("无法将 {name} API Key 保存到钥匙串"))
}

#[cfg(target_os = "macos")]
pub(super) fn clear(item: &Item, name: &str) -> Result<(), String> {
    match delete_generic_password(item.service, &item.account) {
        Ok(()) => Ok(()),
        Err(error) if error.code() == ITEM_NOT_FOUND => Ok(()),
        Err(_) => Err(format!("无法从钥匙串清除 {name} API Key")),
    }
}

#[cfg(not(target_os = "macos"))]
pub(super) fn get(_item: &Item, _name: &str) -> Result<Option<String>, String> {
    Ok(None)
}

#[cfg(not(target_os = "macos"))]
pub(super) fn save(_item: &Item, name: &str, _key: &str) -> Result<(), String> {
    Err(format!("{name} API Key 需要使用 macOS 钥匙串"))
}

#[cfg(not(target_os = "macos"))]
pub(super) fn clear(_item: &Item, name: &str) -> Result<(), String> {
    Err(format!("{name} API Key 需要使用 macOS 钥匙串"))
}

#[cfg(any(target_os = "macos", test))]
fn normalize(key: &str) -> Option<&str> {
    let key = key.trim();
    if key.is_empty() || key.len() > 512 || !key.bytes().all(|byte| byte.is_ascii_graphic()) {
        return None;
    }
    Some(key)
}

#[cfg(test)]
mod tests {
    use super::normalize;

    #[test]
    fn trims_pasted_key_whitespace() {
        assert_eq!(normalize("\n sk-test-key \r\n"), Some("sk-test-key"));
    }

    #[test]
    fn rejects_bad_keys_without_echoing_them() {
        for key in ["", " ", "sk-secret key", "sk-密钥", "sk-secret\r\nx"] {
            assert_eq!(normalize(key), None);
        }
        assert_eq!(normalize(&"s".repeat(513)), None);
    }
}
