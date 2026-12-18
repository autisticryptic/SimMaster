# 在 Android 手机上核对无忧行设置

`read_phone.py` 是单独运行的只读脚本。电脑上有 Python 3 和 `adb` 即可使用。无需安装 SimAdmin，也不用连接 410。脚本不限制无忧行或 Android 的版本，缺少版本信息时照常运行。

## 第一次运行

在自己的 Android 手机开启 USB 调试，用数据线连接电脑，解锁手机并确认电脑的调试授权。在仓库根目录打开 PowerShell，先查看卡槽。

```powershell
$script = '.\backend\src\connectivity\app_voice\providers\jegotrip\tools\read_phone.py'
python -X utf8 $script
```

如果 `python` 无法运行，把它替换成 `py -3` 或 `& '解释器完整路径'`。只有一台 ADB 设备在线时会自动选中。多台在线时，先运行 `adb devices`，把下面的 `SERIAL` 换成目标手机第一列的序列号。

```powershell
adb devices
python -X utf8 $script -s SERIAL --root
```

`-s` 和 `--serial` 等效。指定后，所有手机命令只发给这台设备。序列号写错、设备离线或未授权时会直接提示，脚本不会切换到其他设备。

## 读取连接和音频设置

手机已有 root 权限时，按上一步 `slots` 中的编号选择卡槽。以下以第 1 槽为例，首次运行时在手机上确认 `su` 授权。

```powershell
python -X utf8 $script --root --slot 1
```

默认只在终端显示结果。想保留对照记录时，用 `--output` 指定新文件。示例目录已被本仓库忽略。

```powershell
New-Item -ItemType Directory -Force '.\.local\jegotrip\phone' | Out-Null
python -X utf8 $script --root --slot 1 --output '.\.local\jegotrip\phone\01.json'
```

换卡后，等手机识别新卡，在无忧行里核对当前号码，再用实际卡槽编号运行一次。手动把文件名改为 `02.json` 等即可。已有文件不会被覆盖。无需一次接入所有卡。

`--slot` 只筛选系统卡槽读数，编号从 1 开始。选定的槽须为 `READY` 或 `LOADED`。读取前后如果卡槽状态、运营商代码、当前 Android 用户或应用安装路径改变，脚本会丢弃结果。同运营商换卡可能产生完全相同的读数，读取期间请保持卡和账号不变。

## 看报告

在支持五个线路页签的版本中，打开「SIM 卡 → 新建 WLAN 线路 → 无忧行」并选择脚本输出的 JSON 文件。浏览器在本地预览卡槽、运营商代码和可识别的音频编码，不上传文件。此操作可跳过。首次关联时仍需本人完成认证，已有线路直接从概览启动接收。

- `app_version`、`app_version_code`、`android_api` 和 `android_release` 只供参考，无法确定时为 `null`。`background_app_op` 是系统对应用后台活动的设置。
- `slots` 列出卡槽状态和可用的运营商代码 `mcc_mnc`。没有读数时可能为空。
- `sdk_settings.values` 列出手机端筛选出的连接、保活、音频编码、打包时间和抖动缓冲等设置。列表中可能同时有多个历史配置的值。脚本无法确认哪一份属于当前账号或卡槽，不能直接用它覆盖线路配置。
- `hosting_status` 固定为 `not_checked`。报告不包含登录令牌、SIP 密码或授信设备标识，不能直接导入 SimAdmin 登录或开通托管。实际托管状态需在对应线路上验证。

| `sdk_settings.state` | 含义和处理 |
| --- | --- |
| `not_requested` | 本次仅查看系统信息。要读取设置，使用 `--root`。 |
| `observed` | 读到至少一个已知字段。未列出的字段保持未知。 |
| `no_readable_fields` | 扫描已完成，未匹配到可读字段。文件可能未生成、格式变化、不可读或不含已知字段。 |
| `unavailable` | 目录不可用或读取中断。检查手机连接、当前 Android 用户和访问权限。 |

`--root` 只在手机端筛选当前 Android 用户下 `com.cmi.jegotrip` 应用外部目录 `files/profiles/*/provision*.xml` 的已知明文字段。最多检查 16 个文件，每个读取前 256 KiB，最多返回 128 个匹配项。完整文件和配置目录名不会传回电脑。新版本更换目录或格式后，可单独调整或替换此脚本。无需修改 SimAdmin、重新编译或清除应用数据。
