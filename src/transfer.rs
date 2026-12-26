use super::*;
use std::path::Path;
use zeroize::Zeroizing;

const FORMAT: &str = "sessiondesk-credential";
const MAX_FILE: u64 = 1024 * 1024;

pub enum Outcome {
    Exported(PathBuf),
    Imported(State),
    Cancelled,
}
pub fn export(id: String) -> mpsc::Receiver<R<Outcome>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let result = (|| {
            let path = rfd::FileDialog::new()
                .set_title("导出账号凭证")
                .add_filter("Codex 账号凭证", &["codexcred"])
                .set_file_name(format!(
                    "codex-account-{}.codexcred",
                    id.chars().take(6).collect::<String>()
                ))
                .save_file();
            let Some(path) = path else {
                return Ok(Outcome::Cancelled);
            };
            let auth = vault::export_auth(&id)?;
            let package = encode(&auth)?;
            write_file(&path, &package)?;
            Ok(Outcome::Exported(path))
        })();
        let _ = tx.send(result);
    });
    rx
}
pub fn import() -> mpsc::Receiver<R<Outcome>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let result = (|| {
            let path = rfd::FileDialog::new()
                .set_title("导入账号凭证")
                .add_filter("Codex 账号凭证", &["codexcred", "json"])
                .pick_file();
            let Some(path) = path else {
                return Ok(Outcome::Cancelled);
            };
            let auth = read_file(&path)?;
            let state = vault::import_auth(&auth)?;
            Ok(Outcome::Imported(state))
        })();
        let _ = tx.send(result);
    });
    rx
}
fn encode(auth: &[u8]) -> R<Zeroizing<Vec<u8>>> {
    let email = vault::auth_email(auth)?;
    let value: Value = serde_json::from_slice(auth).map_err(|_| "登录状态格式异常")?;
    serde_json::to_vec_pretty(
        &json!({"format":FORMAT,"version":1,"email":email,"exportedAt":now(),"auth":value}),
    )
    .map(Zeroizing::new)
    .map_err(|_| "无法生成导出文件".into())
}
fn decode(package: &[u8]) -> R<Zeroizing<Vec<u8>>> {
    if package.len() as u64 > MAX_FILE {
        return Err("文件不是有效账号凭证：大小异常".into());
    }
    let value: Value =
        serde_json::from_slice(package).map_err(|_| "文件不是有效的账号凭证 JSON".to_owned())?;
    let (auth, declared) = if value.get("format").is_some() {
        if value["format"] != FORMAT || value["version"] != 1 {
            return Err("凭证文件格式或版本不支持".into());
        }
        (&value["auth"], value["email"].as_str())
    } else {
        (&value, None)
    };
    let bytes = Zeroizing::new(serde_json::to_vec(auth).map_err(|_| "无法解析凭证内容")?);
    let email = vault::auth_email(&bytes)?;
    if declared.is_some_and(|s| !s.trim().eq_ignore_ascii_case(&email)) {
        return Err("凭证文件中的邮箱与登录身份不一致".into());
    }
    Ok(bytes)
}
fn read_file(path: &Path) -> R<Zeroizing<Vec<u8>>> {
    use std::io::Read;
    let f = fs::File::open(path).map_err(|_| "无法读取所选文件")?;
    if f.metadata().map_err(|_| "无法检查凭证文件")?.len() > MAX_FILE {
        return Err("文件不是有效账号凭证：大小异常".into());
    }
    let mut bytes = Zeroizing::new(Vec::new());
    f.take(MAX_FILE + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "读取凭证文件失败")?;
    decode(&bytes)
}
fn write_file(path: &Path, bytes: &[u8]) -> R<()> {
    let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|_| "无法创建导出文件，请选择可写目录")?;
        file.write_all(bytes)
            .and_then(|_| file.sync_all())
            .map_err(|_| "写入导出凭证失败")?;
        drop(file);
        fs::rename(&temporary, path).map_err(|_| "无法保存导出文件")?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}
pub fn self_test() -> Value {
    let result = (|| -> R<Value> {
        let root = PathBuf::from(
            env::var_os("SESSIONDESK_TEST_ROOT").ok_or("此检查只能在独立测试目录运行")?,
        );
        if !dir().starts_with(&root) || !vault::home()?.starts_with(&root) {
            return Err("测试配置未隔离，已停止".into());
        }
        let auth=br#"{"tokens":{"id_token":"e30.eyJlbWFpbCI6ImFAdGVzdCJ9.x","refresh_token":"fixture-not-a-real-token"}}"#;
        let before = fs::read(vault::home()?.join("auth.json")).ok();
        let package = encode(auth)?;
        let dir = env::temp_dir().join(format!("sessiondesk-transfer-{}", std::process::id()));
        fs::create_dir_all(&dir).map_err(|_| "测试目录创建失败")?;
        let path = dir.join("fixture.codexcred");
        write_file(&path, &package)?;
        let plain = read_file(&path)?;
        let state = vault::import_auth(&plain)?;
        let readback = vault::export_auth(&state.id)?;
        let identity_ok = vault::auth_email(&readback)? == "a@test";
        let _ = fs::remove_file(path);
        let _ = fs::remove_dir(dir);
        Ok(
            json!({"ok":identity_ok,"emailPreserved":identity_ok,"localSnapshotEncrypted":vault::has(&state.id),"activeAuthUnchanged":fs::read(vault::home()?.join("auth.json")).ok()==before,"onlyFixtureCredentialsUsed":true,"passwordRequired":false}),
        )
    })();
    match result {
        Ok(v) => v,
        Err(e) => json!({"ok":false,"error":e}),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    const AUTH: &[u8] =
        br#"{"tokens":{"id_token":"e30.eyJlbWFpbCI6ImFAdGVzdCJ9.x","refresh_token":"fixture"}}"#;
    #[test]
    fn package_roundtrip_and_raw_auth() {
        let package = encode(AUTH).unwrap();
        let decoded = decode(&package).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(AUTH).unwrap(),
            serde_json::from_slice::<Value>(&decoded).unwrap()
        );
        assert_eq!(vault::auth_email(&decode(AUTH).unwrap()).unwrap(), "a@test");
    }
    #[test]
    fn invalid_package_does_not_import() {
        assert!(decode(b"invalid").is_err());
        assert!(decode(br#"{"format":"sessiondesk-credential","version":5}"#).is_err());
        assert!(decode(br#"{"tokens":{}}"#).is_err());
        let mut value: Value = serde_json::from_slice(&encode(AUTH).unwrap()).unwrap();
        value["email"] = json!("other@test");
        assert!(decode(&serde_json::to_vec(&value).unwrap()).is_err());
        assert!(decode(&vec![b' '; MAX_FILE as usize + 1]).is_err());
    }
}
