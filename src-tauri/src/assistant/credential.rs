#[cfg(target_os = "macos")]
use security_framework::passwords::{
    delete_generic_password, generic_password, set_generic_password, PasswordOptions,
};

#[cfg(target_os = "macos")]
const SERVICE: &str = "com.sansan.deskmon.deepseek";
#[cfg(target_os = "macos")]
const ACCOUNT: &str = "api-key";
#[cfg(target_os = "macos")]
const ITEM_NOT_FOUND: i32 = -25300; // macOS errSecItemNotFound
#[cfg(not(target_os = "macos"))]
const UNSUPPORTED: &str = "DeepSeek API Key 需要使用 macOS 钥匙串";

#[cfg(target_os = "macos")]
pub(super) fn get() -> Result<Option<String>, String> {
    match generic_password(PasswordOptions::new_generic_password(SERVICE, ACCOUNT)) {
        Ok(bytes) => {
            let key = String::from_utf8(bytes).map_err(|_| "钥匙串中的 DeepSeek API Key 无效")?;
            let key = normalize(&key).map_err(|_| "钥匙串中的 DeepSeek API Key 无效")?;
            Ok(Some(key.to_owned()))
        }
        Err(error) if error.code() == ITEM_NOT_FOUND => Ok(None),
        Err(_) => Err("无法从钥匙串读取 DeepSeek API Key".into()),
    }
}

#[cfg(target_os = "macos")]
pub(super) fn save(key: &str) -> Result<(), String> {
    let key = normalize(key)?;
    set_generic_password(SERVICE, ACCOUNT, key.as_bytes())
        .map_err(|_| "无法将 DeepSeek API Key 保存到钥匙串".into())
}

#[cfg(target_os = "macos")]
pub(super) fn clear() -> Result<(), String> {
    match delete_generic_password(SERVICE, ACCOUNT) {
        Ok(()) => Ok(()),
        Err(error) if error.code() == ITEM_NOT_FOUND => Ok(()),
        Err(_) => Err("无法从钥匙串清除 DeepSeek API Key".into()),
    }
}

#[cfg(not(target_os = "macos"))]
pub(super) fn get() -> Result<Option<String>, String> {
    Ok(None)
}

#[cfg(not(target_os = "macos"))]
pub(super) fn save(_key: &str) -> Result<(), String> {
    Err(UNSUPPORTED.into())
}

#[cfg(not(target_os = "macos"))]
pub(super) fn clear() -> Result<(), String> {
    Err(UNSUPPORTED.into())
}

#[cfg(any(target_os = "macos", test))]
fn normalize(key: &str) -> Result<&str, String> {
    let key = key.trim();
    if key.is_empty() || key.len() > 512 || !key.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err("请输入有效的 DeepSeek API Key".into());
    }
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::normalize;

    #[test]
    fn trims_pasted_key_whitespace() {
        assert_eq!(normalize("\n sk-test-key \r\n"), Ok("sk-test-key"));
    }

    #[test]
    fn rejects_bad_keys_without_echoing_them() {
        for key in ["", " ", "sk-secret key", "sk-密钥", "sk-secret\r\nx"] {
            assert_eq!(normalize(key), Err("请输入有效的 DeepSeek API Key".into()));
        }
        assert_eq!(
            normalize(&"s".repeat(513)),
            Err("请输入有效的 DeepSeek API Key".into())
        );
    }
}
