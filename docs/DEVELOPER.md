# 开发与交付

开发基线：`autisticryptic/SimMaster` 的 `master`。先读[交接](HANDOFF.md)，核对工作区和目标远端。不要从旧克隆合并已清理的历史；有未提交修改时先私下备份，再单独审查和迁移需要的源码。

## 代码入口

| 目录 | 用途 |
| --- | --- |
| `backend/src/api/` | HTTP、认证和请求模型 |
| `backend/src/connectivity/` | 共享协议、蜂窝 IMS、VoWiFi 和独立应用线路 |
| `backend/src/hardware/`、`services/`、`platform/` | 设备驱动、线路编排、状态持久化与网络隔离 |
| `frontend/src/`、`frontend/tests/`、`frontend/e2e/` | Web 工作台、单测和隔离浏览器测试 |
| `deploy/` | 安装器与设备资源 |
| `.github/workflows/`、`.github/scripts/` | CI、自动化测试与发布策略 |
| `bruno-api/` | [接口集合](../bruno-api/README.md)，环境和凭据仅保存在本机 |

接口变更要核对路由、权限、版本冲突、数据归属、前端类型、错误映射和真实页面。线路必须显式选用 `line_id`，不得默认选第一台 modem。区分历史观察和当前就绪，不因刷新丢弃未保存的编辑。

## 本地与公开仓库

根目录 `scripts/` 和 `offline-registration-sim/` 是本机私有工具，不随克隆和发布包分发。公开工作流不能依赖、上传或从旧历史取回它们。`.github/scripts/` 是独立的 CI 目录。提交前逐文件核对 `git diff --cached` 与未跟踪文件，避免加入设备资料、私人测试报告、截图、导出配置、数据库或日志。

前端开发代理通过 `VITE_API_PROXY_TARGET` 指定目标；不要在源码中写入真实设备地址。设备、运营商业务、付费操作和部署均需独立授权。先确认硬件所有权，参考[架构](ARCHITECTURE.md)与 [IMS 排障](IMS.md)。

## 验证与发布

本机只做静态检查，Rust、前端、浏览器和编译后的测试在 GitHub Actions 执行。新增 Rust 用例必须被过滤器实际选中。零用例、仅编译或依赖缺失不能算通过。模拟总线、浏览器和测试端点不得连接真实设备。

- [Validate Beta Refactor](../.github/workflows/beta-validation.yml)：后端回归、私有 D-Bus、接口与前端检查。
- [Build-Release](../.github/workflows/build-release.yml)：前端和后端测试、ARM64 与 AMD64 的 Linux musl 安装包。公开仓库不运行本地专属的四组注册模拟，不将它们计为通过。
- [Frontend Checks](../.github/workflows/frontend-checks.yml)：路径匹配时运行前端检查。按目标提交核对运行结果，不借用其他提交的结果。

```sh
python -B -m unittest discover -s .github/scripts -p 'test_documentation_layout.py'
python -B -m unittest discover -s .github/scripts -p 'test_release*.py'
```

普通推送只生成 Actions 制品，不写产物分支。正式发布需在 `master` 上明确手动授权，且版本、回归、双架构和标签检查全部通过。不可覆盖已存在的发布。下载后先验证来源、外部摘要、归档路径和包内清单，再按[安装指南](INSTALL.md)部署。CI 通过不代表已在真实设备接收短信或接听来电。
