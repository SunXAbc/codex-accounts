use super::*;
use std::{ffi::c_void, path::Path};
#[repr(C)]
struct Blob {
    len: u32,
    data: *mut u8,
}
#[link(name = "crypt32")]
unsafe extern "system" {
    fn CryptProtectData(
        a: *const Blob,
        b: *const u16,
        c: *const Blob,
        d: *mut c_void,
        e: *mut c_void,
        f: u32,
        g: *mut Blob,
    ) -> i32;
    fn CryptUnprotectData(
        a: *const Blob,
        b: *mut *mut u16,
        c: *const Blob,
        d: *mut c_void,
        e: *mut c_void,
        f: u32,
        g: *mut Blob,
    ) -> i32;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn LocalFree(p: *mut c_void) -> *mut c_void;
}
fn crypt(bytes: &[u8], encrypt: bool) -> R<Vec<u8>> {
    let a = Blob {
        len: bytes.len().try_into().map_err(|_| "登录文件过大")?,
        data: bytes.as_ptr() as *mut u8,
    };
    let mut out = Blob {
        len: 0,
        data: std::ptr::null_mut(),
    };
    let ok = unsafe {
        if encrypt {
            CryptProtectData(
                &a,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                1,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &a,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                1,
                &mut out,
            )
        }
    };
    if ok == 0 {
        return Err("登录状态加密/解密失败，请在原 Windows 用户下操作".into());
    }
    let result = unsafe { std::slice::from_raw_parts(out.data, out.len as usize).to_vec() };
    unsafe {
        LocalFree(out.data.cast());
    }
    Ok(result)
}
pub fn event(message: &str) {
    let _ = fs::create_dir_all(dir());
    let path = dir().join("operations.jsonl");
    if path.metadata().is_ok_and(|m| m.len() > 256 * 1024) {
        let _ = fs::rename(&path, dir().join("operations.previous.jsonl"));
    }
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{}", json!({"time": now(), "stage": message}));
    }
}
pub fn latest_stage() -> Option<String> {
    let text = fs::read_to_string(dir().join("operations.jsonl")).ok()?;
    let value: Value = serde_json::from_str(text.lines().last()?).ok()?;
    if now().saturating_sub(value["time"].as_u64()?) > 600 {
        return None;
    }
    value["stage"].as_str().map(str::to_owned)
}
pub fn home() -> R<PathBuf> {
    env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join(".codex")))
        .ok_or("找不到 Codex 目录".into())
}
fn file(id: &str) -> R<PathBuf> {
    if id.len() != 64 || !id.bytes().all(|x| x.is_ascii_hexdigit()) {
        return Err("账号标识异常".into());
    }
    Ok(dir().join("vault").join(format!("{id}.dpapi")))
}
pub fn has(id: &str) -> bool {
    file(id).is_ok_and(|p| p.is_file())
}
fn email_from_auth(bytes: &[u8]) -> R<String> {
    let v: Value = serde_json::from_slice(bytes).map_err(|_| "登录文件格式异常")?;
    let token = v["tokens"]["id_token"]
        .as_str()
        .ok_or("此登录状态不是 ChatGPT 账号")?;
    let payload = token.split('.').nth(1).ok_or("身份数据不完整")?;
    let mut data = Vec::new();
    let mut bits = 0u32;
    let mut n = 0;
    for c in payload.bytes().take_while(|&c| c != b'=') {
        let i = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return Err("身份数据编码异常".into()),
        };
        bits = (bits << 6) | i as u32;
        n += 6;
        if n >= 8 {
            n -= 8;
            data.push((bits >> n) as u8);
            bits &= (1 << n) - 1;
        }
    }
    let claims: Value = serde_json::from_slice(&data).map_err(|_| "身份信息不可读")?;
    let email = claims["email"].as_str().ok_or("登录状态缺少邮箱")?;
    if v["tokens"]["refresh_token"]
        .as_str()
        .is_none_or(|s| s.is_empty())
    {
        return Err("登录状态缺少刷新凭证，请重新登录一次".into());
    }
    Ok(email.trim().to_owned())
}
pub fn auth_email(bytes: &[u8]) -> R<String> {
    email_from_auth(bytes)
}
fn identity(bytes: &[u8]) -> R<String> {
    Ok(digest(&email_from_auth(bytes)?.to_lowercase()))
}
pub fn saved_email(id: &str) -> Option<String> {
    email_from_auth(&read(id).ok()?).ok()
}
fn checked(bytes: &[u8], id: &str) -> R<()> {
    if identity(bytes)? != id {
        return Err("登录文件与当前查询账号不符，未写入".into());
    }
    Ok(())
}
pub(crate) fn atomic(path: &Path, bytes: &[u8]) -> R<()> {
    fs::create_dir_all(path.parent().ok_or("路径异常")?).map_err(|_| "无法创建保存目录")?;
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut f = fs::File::create(&tmp).map_err(|_| "无法创建临时文件")?;
    f.write_all(bytes)
        .and_then(|_| f.sync_all())
        .map_err(|_| "写入失败")?;
    drop(f);
    fs::rename(&tmp, path).map_err(|_| "替换文件失败，请重试".into())
}
pub fn save(id: &str) -> R<()> {
    save_from_home(id, &home()?)
}
pub fn save_from_home(id: &str, source: &Path) -> R<()> {
    let bytes = fs::read(source.join("auth.json")).map_err(|_| "无法读取登录状态")?;
    checked(&bytes, id)?;
    atomic(&file(id)?, &crypt(&bytes, true)?)
}
fn read(id: &str) -> R<Vec<u8>> {
    let bytes = crypt(
        &fs::read(file(id)?).map_err(|_| "该账号尚未保存登录状态，请登录后保存一次")?,
        false,
    )?;
    checked(&bytes, id)?;
    Ok(bytes)
}
pub fn remove(id: &str) -> R<()> {
    let p = file(id)?;
    if p.exists() {
        fs::remove_file(p).map_err(|_| "删除登录快照失败")?;
    }
    Ok(())
}
pub fn export_auth(id: &str) -> R<zeroize::Zeroizing<Vec<u8>>> {
    let _guard = Lock::acquire()?;
    if let Ok(bytes) = fs::read(home()?.join("auth.json")) {
        if identity(&bytes).is_ok_and(|current| current == id) {
            save(id)?;
        }
    }
    read(id).map(zeroize::Zeroizing::new)
}
pub fn usage_material(id: &str) -> R<(zeroize::Zeroizing<Vec<u8>>, Vec<u8>)> {
    let encrypted =
        fs::read(file(id)?).map_err(|_| "未保存登录状态，请先保存或预登录".to_owned())?;
    let saved = crypt(&encrypted, false)?;
    checked(&saved, id)?;
    if let Ok(active) = fs::read(home()?.join("auth.json")) {
        if identity(&active).is_ok_and(|current| current == id) {
            return Ok((zeroize::Zeroizing::new(active), encrypted));
        }
    }
    Ok((zeroize::Zeroizing::new(saved), encrypted))
}
pub fn update_usage_auth(id: &str, original_snapshot: &[u8], auth: &[u8]) -> R<()> {
    checked(auth, id)?;
    let _guard = Lock::acquire()?;
    let path = file(id)?;
    if fs::read(&path).map_err(|_| "无法检查登录状态")? != original_snapshot {
        return Ok(());
    }
    atomic(&path, &crypt(auth, true)?)
}
pub fn import_auth(bytes: &[u8]) -> R<State> {
    let email = auth_email(bytes)?;
    let state = parse_account_read(&json!({"account":{"type":"chatgpt","email":email}}))?;
    let _guard = Lock::acquire()?;
    let mut book = load_book()?;
    let path = file(&state.id)?;
    let previous = match fs::read(&path) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return Err("无法读取已有账号快照，未导入".into()),
    };
    let encrypted = crypt(bytes, true)?;
    atomic(&path, &encrypted)?;
    save_row(&mut book, &state, now());
    if write_book(&book, &dir().join("accounts.json")).is_err() {
        let rollback = if let Some(previous) = previous {
            atomic(&path, &previous)
        } else {
            fs::remove_file(&path).map_err(|_| "清理失败".into())
        };
        return Err(if rollback.is_err() {
            "账号列表写入失败，快照回滚失败，请检查文件权限"
        } else {
            "账号列表写入失败，已恢复原快照"
        }
        .into());
    }
    Ok(state)
}
fn ps(script: &str, args: &[&std::ffi::OsStr]) -> R<String> {
    let out = Command::new(powershell_path())
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            script,
        ])
        .args(args)
        .creation_flags(0x08000000)
        .output()
        .map_err(|_| "无法运行桌面重启操作")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let detail = if stderr.contains("foreground-not-confirmed") {
            "无法聚焦 Codex 窗口，请先打开 Codex 再重试"
        } else if stderr.contains("no-visible-window") {
            "Codex 当前没有可见窗口，请打开 Codex 窗口后重试"
        } else if stderr.contains("release-modifier") {
            "请松开 Ctrl、Alt、Shift、Win 键后重试"
        } else if stderr.contains("quit-timeout") {
            "Codex 未响应退出快捷键，登录文件未覆盖；请正常退出 Codex 后重试"
        } else {
            "桌面退出或定位失败，未覆盖登录文件，请查看操作记录"
        };
        return Err(detail.into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}
const FIND: &str = r#"$ErrorActionPreference='Stop'; $p=Get-CimInstance Win32_Process | Where-Object { $_.Name -eq 'ChatGPT.exe' -and $_.ExecutablePath -match '\\OpenAI\.Codex_' } | Select-Object -First 1; if($p){$p.ExecutablePath}else{$a=Get-AppxPackage OpenAI.Codex | Select-Object -First 1; if(!$a){throw 'missing'}; Join-Path $a.InstallLocation 'app\ChatGPT.exe'}"#;
// Ctrl+Q is the application's Quit command. WM_CLOSE can hide its window.
const CLOSE: &str = r#"
$ErrorActionPreference='Stop'
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class SessionDeskQuit {
 [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
 [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h,int n);
 [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
 [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h,out uint pid);
 [DllImport("user32.dll")] public static extern short GetAsyncKeyState(int key);
 [DllImport("user32.dll")] public static extern void keybd_event(byte key,byte scan,uint flags,UIntPtr extra);
}
'@
$all=@(Get-Process ChatGPT -ErrorAction SilentlyContinue | Where-Object {$_.Path -match '\\OpenAI\.Codex_'})
if(!$all){exit 0}
$main=$all | Where-Object {$_.MainWindowHandle -ne 0} | Select-Object -First 1
if(!$main){throw 'no-visible-window: open Codex and retry'}
$hwnd=$main.MainWindowHandle
$null=[SessionDeskQuit]::ShowWindow($hwnd,9)
$null=[SessionDeskQuit]::SetForegroundWindow($hwnd)
Start-Sleep -Milliseconds 200
[uint32]$foregroundPid=0
$null=[SessionDeskQuit]::GetWindowThreadProcessId([SessionDeskQuit]::GetForegroundWindow(),[ref]$foregroundPid)
if($foregroundPid -ne $main.Id){throw 'foreground-not-confirmed'}
foreach($key in @(16,17,18,91,92)){if([SessionDeskQuit]::GetAsyncKeyState($key) -lt 0){throw 'release-modifier-keys-and-retry'}}
try {
 [SessionDeskQuit]::keybd_event(17,0,0,[UIntPtr]::Zero)
 [SessionDeskQuit]::keybd_event(81,0,0,[UIntPtr]::Zero)
} finally {
 [SessionDeskQuit]::keybd_event(81,0,2,[UIntPtr]::Zero)
 [SessionDeskQuit]::keybd_event(17,0,2,[UIntPtr]::Zero)
}
$until=(Get-Date).AddSeconds(30)
do {
 $remaining=@(Get-Process ChatGPT -ErrorAction SilentlyContinue | Where-Object {$_.Path -match '\\OpenAI\.Codex_'})
 if(!$remaining){exit 0}
 Start-Sleep -Milliseconds 200
} while((Get-Date) -lt $until)
throw 'quit-timeout: desktop still running'
"#;
fn launch(exe: &str) -> R<()> {
    let mut child = None;
    if exe.to_lowercase().contains("\\windowsapps\\") {
        ps(r#"$ErrorActionPreference='Stop'; $pkg=Get-AppxPackage -Name OpenAI.Codex | Sort-Object Version -Descending | Select-Object -First 1; if(!$pkg){throw 'package-missing'}; $entry='shell:AppsFolder\'+$pkg.PackageFamilyName+'!App'; Start-Process -FilePath (Join-Path $env:WINDIR 'explorer.exe') -ArgumentList $entry -WindowStyle Hidden; Write-Output $entry"#, &[]).map_err(|_| "无法通过安装包入口重新启动 Codex")?;
        event("已通过 Windows 安装包入口请求启动 Codex");
    } else {
        let mut command = Command::new(exe);
        if env::var_os("SESSIONDESK_TEST_ACCESSIBILITY").is_some() {
            command.arg("--force-renderer-accessibility");
        }
        let started = command.spawn().map_err(|_| "无法重新启动 Codex")?;
        event(&format!("已发出启动请求，启动进程 {}", started.id()));
        child = Some(started);
    }
    let started = Instant::now();
    loop {
        let pids = desktop_pids()?;
        if !pids.is_empty() {
            event(&format!("检测到 Codex 桌面进程 {:?}", pids));
            return Ok(());
        }
        if let Some(child) = child.as_mut() {
            if let Ok(Some(status)) = child.try_wait() {
                if !status.success() {
                    return Err("Codex 启动进程返回失败".into());
                }
            }
        }
        if started.elapsed() > Duration::from_secs(15) {
            return Err("已发出启动请求，但未检测到桌面进程".into());
        }
        thread::sleep(Duration::from_millis(250));
    }
}
fn desktop_pids() -> R<Vec<u32>> {
    let value = ps(
        r#"$pids=@(Get-Process ChatGPT -ErrorAction SilentlyContinue | Where-Object {$_.Path -match '\\OpenAI\.Codex_'} | Select-Object -ExpandProperty Id); ConvertTo-Json -Compress -InputObject $pids"#,
        &[],
    )?;
    serde_json::from_str(&value).map_err(|_| "无法核对桌面进程".into())
}
pub fn switch(id: &str) -> R<State> {
    let _guard = Lock::acquire()?;
    event("开始恢复账号，正在校验加密快照");
    let target = read(id)?;
    let path = home()?.join("auth.json");
    if let Ok(bytes) = fs::read(&path) {
        if let Ok(previous_id) = identity(&bytes) {
            atomic(&file(&previous_id)?, &crypt(&bytes, true)?)?;
        }
    }
    let exe = ps(FIND, &[])?;
    if !Path::new(&exe).is_file() {
        return Err("找不到桌面端启动文件，未切换".into());
    }
    event(&format!("退出前桌面进程 {:?}", desktop_pids()?));
    event("正在请求 Codex 退出，等待后台进程结束");
    if let Err(e) = ps(CLOSE, &[]) {
        event("退出未完成；未覆盖登录文件，请查看错误后重试");
        return Err(e);
    }
    event("旧 Codex 进程已退出");
    let after_close = (|| {
        let bytes = fs::read(&path).map_err(|_| "退出后无法读取登录文件")?;
        let previous_id = identity(&bytes)?;
        atomic(&file(&previous_id)?, &crypt(&bytes, true)?)?;
        Ok::<_, String>(bytes)
    })();
    let previous = match after_close {
        Ok(bytes) => bytes,
        Err(e) => {
            let _ = launch(&exe);
            return Err(e);
        }
    };
    // Desktop shutdown can write its old account over the new browser login.
    // Keep the latest tokens if they belong to the selected account, otherwise
    // restore the saved target and retain the desktop's account for rollback.
    let target = if identity(&previous)? == id {
        previous.clone()
    } else {
        target
    };
    let result = restore_transaction(&path, &target, &previous, || {
        event("正在恢复目标账号并核对身份");
        let state = probe(None)?;
        if state.id != id {
            return Err("恢复后身份核对失败".into());
        }
        save(id)?;
        event("身份核对通过，正在重新启动 Codex");
        launch(&exe)?;
        Ok(state)
    });
    if result.is_err() {
        event("切换失败，已尝试回滚，正在重新打开 Codex");
        let _ = launch(&exe);
    } else {
        event("登录状态已恢复，已发起 Codex 启动");
    }
    result
}
fn restore_transaction<T>(
    path: &Path,
    target: &[u8],
    previous: &[u8],
    apply: impl FnOnce() -> R<T>,
) -> R<T> {
    let result = atomic(path, target).and_then(|_| apply());
    if result.is_err() && atomic(path, previous).is_err() {
        return Err("切换失败且回滚失败；原账号加密快照仍保留，请选择原账号恢复".into());
    }
    result
}
pub(crate) struct Lock {
    _file: fs::File,
}
impl Lock {
    pub(crate) fn acquire() -> R<Self> {
        use std::os::windows::fs::OpenOptionsExt;
        fs::create_dir_all(dir()).map_err(|_| "无法创建目录")?;
        let file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .share_mode(0)
            .custom_flags(0x04000000)
            .open(dir().join("switch.lock"))
            .map_err(|_| "另一个管理器正在切换或保存，请稍后重试")?;
        Ok(Self { _file: file })
    }
}
pub fn save_current() -> R<Value> {
    let _guard = Lock::acquire()?;
    let state = probe(None)?;
    save(&state.id)?;
    let bytes = read(&state.id)?;
    checked(&bytes, &state.id)?;
    let mut book = load_book()?;
    save_row(&mut book, &state, now());
    write_book(&book, &dir().join("accounts.json")).map_err(|_| "保存账号列表失败")?;
    Ok(
        json!({"ok":true,"label":state.label,"encryptedSnapshot":true,"identityVerified":true,"desktopRestarted":false}),
    )
}
pub fn diagnose() -> R<Value> {
    let accounts = load_book()?.iter().map(|(id,label,_)| {
        let checked = read(id);
        json!({"label":label,"hasSnapshot":has(id),"snapshotIdentityVerified":checked.is_ok(),"error":checked.err()})
    }).collect::<Vec<_>>();
    let current = probe(None).map(|s| s.label).ok();
    Ok(
        json!({"version":env!("CARGO_PKG_VERSION"),"cliAccountLabel":current,"desktopProcessIds":desktop_pids()?,"accounts":accounts,"latestStage":latest_stage(),"desktopRestartPerformedByDiagnose":false}),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dpapi_roundtrip() {
        let b = b"test-login-state";
        let c = crypt(b, true).unwrap();
        assert_ne!(c, b);
        assert_eq!(crypt(&c, false).unwrap(), b);
        let mut bad = c;
        bad[0] ^= 1;
        assert!(crypt(&bad, false).is_err());
    }
    #[test]
    fn rejects_bad_identity() {
        assert!(checked(br#"{"tokens":{}}"#, &digest("a@test")).is_err());
        assert!(file("../other").is_err());
    }
    #[test]
    fn replace_file() {
        let p = env::temp_dir().join(format!("sessiondesk-vault-test-{}", std::process::id()));
        atomic(&p, b"one").unwrap();
        atomic(&p, b"two").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"two");
        fs::remove_file(p).unwrap();
    }
    #[test]
    fn identity_match_and_mismatch() {
        let bytes =
            br#"{"tokens":{"id_token":"e30.eyJlbWFpbCI6ImFAdGVzdCJ9.x","refresh_token":"sample"}}"#;
        assert!(checked(bytes, &digest("a@test")).is_ok());
        assert!(checked(bytes, &digest("b@test")).is_err());
    }
    #[test]
    fn restore_rolls_back_failed_validation() {
        let p = env::temp_dir().join(format!("sessiondesk-rollback-{}", std::process::id()));
        atomic(&p, b"previous").unwrap();
        let result: R<()> = restore_transaction(&p, b"target", b"previous", || {
            assert_eq!(fs::read(&p).unwrap(), b"target");
            Err("validation failed".into())
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&p).unwrap(), b"previous");
        assert!(restore_transaction(&p, b"target", b"previous", || Ok(())).is_ok());
        assert_eq!(fs::read(&p).unwrap(), b"target");
        fs::remove_file(p).unwrap();
    }
    #[test]
    fn locate_desktop() {
        let p = ps(FIND, &[]).unwrap();
        assert!(Path::new(&p).is_file());
    }
}
