# Codex 账号管理

Windows 上的 Codex 本地账号管理工具，使用 Rust 和 egui 编写。

有几个账号需要轮换时，可以把登录状态分别保存下来，切换时恢复对应账号并重新打开 Codex。也可以先在浏览器里登录下一个账号，当前 Codex 继续使用。

## 能做什么

- 保存当前账号，列表中显示完整邮箱和保存时间。
- 查看每个账号的 5 小时、每周剩余额度和积分余额。
- 查看每个账号的真实 Token 累计用量，并在标题栏看到已读取账号的总和。
- 在“Token 统计”分页按日期查看每日 Token 柱状图和账号累计值。
- 在独立目录里预登录其他账号，完成后加入列表。
- 选择账号后恢复登录状态，退出并重启 Codex。
- 导出和导入单个账号的凭证文件。
- 把账号数据放在程序旁边，方便在本机整理或备份。
- 在窗口底部提供 GitHub 开源项目链接。

## 界面

截图使用示例账号，没有真实登录凭证。

### 账号列表

![账号列表](docs/images/accounts.png)

### 添加和导入

![添加账号](docs/images/add-account.png)

### 导入完成

![导入完成](docs/images/imported-account.png)

## 使用

需要先在 Windows 上安装并打开官方 Codex。本仓库只提供源码。

**保存当前账号**：点击左上角“＋”，选择“保存当前登录账号”。已有账号会更新保存时间。

**提前登录**：点击“＋”里的“从浏览器登录新账号”。在浏览器完成官方授权后，账号会加入列表。预登录期间，当前 Codex 继续使用。取消授权后应从程序重新开始，原来的浏览器回调地址会失效。

**切换账号**：点击账号行最右侧的开关。程序备份当前状态，正常退出 Codex，恢复目标账号的 `auth.json`，再重新启动。桌面端状态和凭证有效性仍由 Codex 及服务端决定。

**导出**：点击账号行的“导出”，保存 `.codexcred` 文件。

**导入**：点击“＋”，再选弹窗底部的“导入凭证”。选择文件后，账号加入列表；相同邮箱会更新已有记录。导入本身不立即切换账号。

导出的文件不设密码，包含完整登录状态，应按账号密码保管。导入到另一台电脑后，程序会用那台电脑的 Windows 用户重新加密保存。已失效的凭证需要重新登录。

## 查看额度

每个账号的邮箱下方显示短期和每周的剩余百分比，右侧显示接口返回的积分余额。这里的百分比是“剩余”，不是“已用”。

打开程序后自动查询；点击左侧刷新图标可以手动更新。默认每 5 分钟刷新一次，打开设置里的“定时刷新”后则每 60 秒刷新。

鼠标移到额度行可以看到重置倒计时和更新时间。服务端没返回的余额显示“未返回”；刷新失败时保留上次值并标注，不会把空值填成 0。

查询使用各账号的独立临时目录，不切换正在使用的 Codex。登录状态失效时会提示重新预登录。不同账号依次查询，首次显示可能需要等几秒。

## Token 用量

Token 数据来自 Codex 的 `account/usage/read` 接口，显示服务端返回的账号累计 Token 和每日用量。程序不会把额度百分比换算成 Token，也不会把未知值填成估算值。标题栏的总和是当前账号列表中已经读取到的账号累计值；仍在查询的账号会显示读取进度。

账号列表中，额度行末尾显示该账号的累计 Token。左侧柱状图图标打开“Token 统计”分页后，可以按日期查看所有已读取账号的每日用量合计，并在下方查看每个账号的累计值。刷新账号状态会同时更新额度和 Token 用量；服务端没有返回用量时会保留错误提示，不影响账号切换。

## 数据放在哪里

默认目录：`%LOCALAPPDATA%\SessionDesk`。

| 文件 | 内容 |
| --- | --- |
| `accounts.json` | 账号列表和保存时间 |
| `vault/*.dpapi` | Windows 当前用户加密的账号快照 |
| `display.json` | 界面设置 |

在 EXE 旁放一个空的 `portable.flag` 文件，程序就会改用旁边的 `data` 目录：

```text
Codex-Accounts/
  Codex-Accounts.exe
  portable.flag
  data/
    accounts.json
    vault/
```

本机加密快照通常只能在原电脑、原 Windows 用户下解密。跨电脑迁移账号时使用导出和导入，不要直接复制 `vault`。

Codex 正在使用的凭证默认是 `%USERPROFILE%\.codex\auth.json`；设置了 `CODEX_HOME` 时，以该目录为准。

## 构建

适用于 Windows 10 2004 及更新版本、Windows 11，Intel/AMD 64 位。实际测试环境为 Windows 10 Pro 22H2 x64。

安装 Rust 和对应的 C/C++ 工具链后：

```powershell
cargo build --release --locked
```

MSVC 目标需要 Visual Studio C++ Build Tools 和 Windows SDK。使用 `x86_64-pc-windows-gnu` 时，需把 MinGW 的 `windres` 放入 PATH。

运行不依赖本机账号的测试：

```powershell
cargo test --locked -- --skip live --skip locate_desktop
```

`live` 和 `locate_desktop` 两项检查会读取本机 Codex 安装或登录状态，适合在已安装并登录的开发机执行。

需要手动指定 CLI 时，可设置 `CODEX_CLI_PATH`。程序也会查找默认安装位置、PATH 和商店安装包。

## 会话与退出

本机删除记录、退出管理器或退出本机账号，不会删除别人已经保存的凭证文件。账号端可在设置中执行[退出所有设备](https://help.openai.com/en/articles/9243857-how-do-i-log-out-of-all-of-my-devices)，会话撤销由服务端处理。

## 字体

内置的 SessionDesk CJK 字体子集来自 Noto Sans SC。版权及授权见 [OFL-NotoSansSC.txt](assets/OFL-NotoSansSC.txt)。
