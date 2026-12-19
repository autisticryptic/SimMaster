# 无忧行原生托管：交付状态与运行说明

> 本文件只描述**当前受支持的原生子集**及其验证证据。它区分「已在 Actions + 官方制品核验的软件行为」与「仍需真实设备/账号/服务验收的部分」，不把前者当作后者。
> 私有部署值、账号 token、SipPwd、证书私钥、内置密钥一律不在此文件、不在 Git 中。
>
> 普通用户最少需要输入什么、哪些属于共享协议参数，以及为什么 UUID 不能替代所有认证材料，见
> [最小配置与授信材料](JEGOTRIP_MINIMUM_CONFIGURATION.md)。只有缺少共享连接参数或服务未就绪时才提供「配置服务」入口。已有线路修改自己的设置，不用重新填写安装模板。

## 无忧行 SIM 托管进度

开发分支 `dev/jegotrip-hosting-esim`。目标是 410 独立托管、接收短信和接听来电。代码用 GitHub Actions 验证，设备验收另记。勾选表示该项已满足本行的验收条件。

外呼作为可选功能保留，单独验证。托管就绪只看注册、接收短信和接听来电。套餐和服务端限制可能影响外呼。旧配置和缺少费用确认的请求仍在本地拒绝。实测来电由用户主动拨入，测试程序不拨出任何真实号码。

### 软件交付

- [x] 01 核对两份历史记录与 Rindt，移除建群和好友管理，保留收件、通话和必要的公共协议处理。见 `28b0ae3`。
- [x] 02 SIM 工作台按线路显示账号和进度，普通基带不显示无忧行面板。切换账号或关闭收件箱后清空原短信视图。
- [x] 03 eSIM 切换只提交一次，覆盖迟到响应、丢失响应、响应正文卡住、回读确认及恢复期间防并发。见 `7484a52`、`e0f4816`。
- [x] 04 Router 连接、TLS 身份校验、可选服务端问候及网关短信解析通过隔离测试。见 `069cb8c`。
- [x] 05 按线路查看已分类的最近 20 条短信，显示来电阶段和媒体启动状态。`e0f4816` 的前端检查、Beta 回归和构建均通过。
- [x] 06 合并空闲长轮询，保留主动唤醒和业务回执，支持取消等待中的重连。保活超时策略默认关闭，启用后保护活动通话。自动清理后保留失败阶段。
- [x] 07 收件箱打开时跟进新短信，隐藏页面或切换线路后停止刷新。迟到结果不会跨线路显示。
- [x] 08 按通话分别展示实际转发的上行和下行 RTP，区分无包、单向和双向，排除 RTCP 和错误来源。
- [x] 09 隔离测试验证离线补收初始位置、重启后的重放去重、续页和事务回滚，以及 TCP Mpath 上连续 128 帧双向转发和序号回绕。
- [x] 09a 接听结果兼容 `calleeEp` 和 `rtpGateway.cp`。已验证缺失、冲突、其他账号或通话的回包不会启动媒体。
- [x] 09b 接入可选 SARC Endpoint 和 ContentDirect，已在隔离环境验证两次握手、双向 RTP、拒绝和挂断清理。实际服务是否接受独立 Router 连接待第 14 项确认。
- [x] 09c 两条媒体通道独立保活。隔离测试覆盖静音后恢复双向 RTP、正常挂断无误报、异常断流保留原因和最终包数，短信接收器维持在线。见 `bff2cba`。
- [x] 09d 来电邀请兼容备用 SDP 和通话服务字段。其他设备接起时结束本地响铃，无需发起远端挂断。被拒的邀请可回收，避免耗尽通话容量。
- [x] 09e 离线提示与补收页同时到达时，已入库的位置不重复请求。保持原 SDK 的起始位置 `-1`。
- [x] 09f 线路显示外部 RTP 接听端、静态 Trunk 监听或 Trunk 注册状态和活动通话数。断线、停用和换线后隐藏旧状态。
- [x] 09g 从原来电邀请提取用户名，验证混合编码下的 PCMA 和 G.729 双向转发。G.729 仅支持已编码的 RTP 透传，接听端需支持对应格式。
- [x] 09h 在接听前校验接听端地址。分机最终应答的音频参数不兼容时，结束 SIP 对话并释放原来电，手动接口允许修正后再接。
- [x] 09i 在线路下显示响铃前拒绝来电的原因和时间。仅保留当前连接的最近一次拒绝，下一通通过检查后清除。
- [x] 09j 原生接收器配置成功后，收件虚拟通道空闲 3 秒发一次控制包。媒体仍为 1 秒。
- [x] 09k 在线和离线的 `Sip.Request` 可直接从网关字段读取发件人和正文，拒绝字段冲突和不完整的附加数据。
- [x] 09l 隔离测试覆盖断线自动重连、旧页重放、续页补收、恢复在线接收和手动停止，验证短信和事件数。
- [x] 09m 单次积压提示跨多页补收，服务端暂时没有更新时等待下一次提示。工作台显示当前连接的补收状态和实际新增短信数。
- [x] 09n 来电持续响铃 120 秒仍无人接听时，释放本地端口并结束原通话。已排队的接听请求、接通后的媒体和其他线路不受该计时器影响。
- [x] 09o 原生收件器可单独设置空闲长轮询的回复时限，验证等待期间仍能收信、重复定时检查不续期、主动唤醒仍按原时限退出。
- [x] 09p 外部 RTP 线路的来电控制已通过 Actions 回归。外呼关闭时也能接听、拒接和挂断。拒接仅限仍在响铃且没有排队接听的原来电。Trunk 仍由分机接听。
- [x] 09q 九条模拟线路共用一个数据库，同时接收相同编号、发送方、时间和正文的短信。停止其中一条后，其余八条继续分别收件。检查 17 条记录归属、通知事件和停止后的运行租约。实网容量单独验收。
- [x] 09r 无忧行线路使用概览、IMS 与 Trunk、短信、自动化、通知五个页签。复用短信列表、Trunk 编辑和通知规则，隐藏硬件专属选项。新建 WLAN 线路只提供可选的手机报告预览和必要认证。浏览器模拟通过，已部署。
- [x] 09s 明确区分 SDK 登录失败、托管注册失败、会话撤销及回执超时。重新认证时核对原账号、线路和版本，保留短信、Trunk 和自动化设置。前端与 Beta 回归已通过。
- [x] 09t 新建线路经本人确认后自动接收。旧线路首次点「恢复自动接收」后才加入开机接收。暂停、会话撤销及明确拒绝不自动重试。概览显示完整绑定号码与可用的登录名，普通 SIM 展示不变。
- [x] 09u 线路自动化共用任务、日志和短信通知规则，增加按线路触发的设备预设任务。无忧行定时维护必须明确指定物理基带。实机尚未安装预设任务，未触发真实脚本或基带操作。
- [x] 09v Router 分配区分明确拒绝和协议规定的节点提示。只有指向原有配置、符合相同 TLS 策略的节点提示才可在原连接、原时限内跟随一次。无效或重复提示停止，不跟随任意地址。
- [x] 09w 对于已配置的直连服务，用独立的请求标识获取初始配置。保留原请求的失败原因，区分传输关闭、明确拒绝、响应格式和字段错误。已有的自定义配置路由不自动改写。
- [x] 09x 首次直连请求随附一次控制包。已建立的指定服务通道可在登录前接收匹配本次发送历史的空确认包。传输确认和 Pong 均不等于登录成功。隔离验证和实机初始配置均通过。
- [x] 09y 仅在同次配置返回的服务域匹配、路由未显式指定且原连接为指定服务时，补齐直连账号请求的路由字段。区分 SDK 明确拒绝、远端 RPC 错误、字段异常、回包不兼容、服务标识变化和状态不匹配。响应异常不引导用户重输密码，也不自动重试。

### 可选外呼

- [x] 核对 Rindt `aeb14f7` 的 `justcall/cmd/monitor/calls.go` 和 `justcall/arcl/rpc.go`。包含创建呼叫、等待接听、远端接听后启动媒体和释放。
- [x] 创建呼叫的编解码、按线路分配请求序号、拒绝和超时处理已在批处理层通过隔离测试。不自动重发创建请求。
- [x] 外呼 A 关联原连接的创建结果与接听、挂断事件。验证同批应答、同编号跨线路、取消和不确定结果不重拨，以及 TCP Mpath 和 ContentDirect 媒体参数。见 `ab00e2b1`。
- [x] 外呼 B 按线路显式启用，默认关闭。逐次确认费用，禁止自动改走其他线路。
- [x] 外呼 C 预留音频端口，接入通话记录、接通、保活、超时和挂断。回环测试验证 PCMA 双向转发和端口释放。
- [x] 外呼 D HTTP 手动拨号和状态展示，验证取消与重复提交。短信发送接口保持关闭。
- [x] 外呼 E 单独验证 Trunk 发起和取消、分机应答和费用授权边界。回环验证覆盖相同 SIP 编号复用、过期取消、分机应答、双向 PCMA 和挂断。见 `671fb99f`。

手动外呼仅用于已托管的原生 Router 线路。需要 `runtime.profile.native_call_control`、原生接收器和 `runtime.call_media.native_lifecycle`，主叫账号及目标都使用含 `+` 的国际号码。`runtime.call_media.outbound_calls` 默认关闭。启用后在对应线路下填入被叫号码和外部音频端的单路 RTP/AVP SDP，需支持 `rtcp-mux`。浏览器不采集或播放通话音频。

`POST /api/non-3gpp/accounts/{line_id}/outbound/calls/prepare` 接收 `expected_revision`、`target`、`sdp`，仅在该连接保留一份待确认请求，60 秒后失效。`POST /api/non-3gpp/accounts/{line_id}/outbound/calls` 提交原版本、号码、`confirmation` 和 `confirm_charges: true`，进入创建前消耗本次确认。HTTP 202 表示已创建，只有媒体握手完成后才显示接通。请求超时或响应丢失时先查看通话记录，不要直接重拨。

分机外呼使用单独的 `runtime.call_media.trunk_outbound` 开关，默认关闭。需要启用 Trunk 并配置 `incoming_binding`、`outgoing_binding`。音频端的 IP 必须与当前 SIP 对端一致，`audio_bind_ip` 必须与 Trunk 本地 IP 一致。分机发起请求后，在对应线路核对号码并确认可能产生的费用，30 秒内未确认则拒绝。分机取消、原连接断开或切换配置后旧确认失效。分机与手动外呼的确认不可互换。服务端接听、媒体准备成功后才向分机发送带本地音频端口的应答。

### 设备验收

- [x] 10 已通过原主机指纹确认 410，核对 ARM64 架构、服务和空闲状态。网络恢复后已有默认路由，时间已同步。
- [x] 11a 410 已升级到 `261b94aa` 并完成整机重启。开机后核对运行文件、首页、SIM 页面资源、健康检查和数据库。
- [ ] 11b 在指定 eSIM 配置上执行真实切换并回读。
- [x] 12a 410 已通过 TLS、Router 分配、初始配置和账号连接，实际进入 `sdk_login_pending`。
- [ ] 12b 取得有效 SDK 登录结果，确认托管注册和收件状态。`b9e123eb` 返回 `app_account_authentication_rejected`，已自动暂停。此版本将多种不可用的登录响应归入同一类别，不能断言是密码错误或授信过期。不要通过重启、编辑数据库或自动重试解除暂停。
- [ ] 13 在线接收一条真实短信，离线期间接收后重新上线补收，核对归属、内容和重复记录。
- [ ] 14 先确认接听端、线路来电就绪和空闲状态，再通知用户拨入。观察响铃，在已配置的接听端接听，双方确认持续可听。分两次验证来电方和接听方挂断，检查端口释放和短信接收状态。仅有 RTP 包不能证明可听。
- [ ] 15 长时间在线，断网恢复后再次收短信和接听来电，停止接收后无残留任务、租约或自动重启。遇到会话撤销不得争抢登录。
- [ ] 16 多线路实机验收。先验证单条线路，再逐条启用已获授权的账号，核对同时在线数、跨线路收件归属、单线停止和其余线路稳定性。账号存储上限 64 条，410 的并发容量尚未测定。

### 长期运行

- [x] 按线路及配置版本记住接收意愿，服务启动约 5 秒后重新检查再启动接收器。手动暂停和明确拒绝阻止下次自动启动。进程内断网重连另行设置，实网恢复见第 15 项。

### 记录方式

每次推进更新本表和验证记录，填写提交、检查结果、阻塞原因及下一步。设备记录只留脱敏的阶段、状态和计数。不要提交号码、短信正文、凭据或本地材料。

| 提交 | GitHub Actions 或现场结果 | 下一步 |
| --- | --- | --- |
| `e0f4816` | 前端 49926219415、Beta 49926219476、构建 49926219471 均通过 | 设备验收待进行 |
| `18ca9be` | 前端和 Rust 回归通过。三项源码检查仍要求旧测试数量或旧版本检查顺序，打包未执行 | 更新检查后验证新提交 |
| `98320ac` | 上述三项检查已通过，文档目录检查要求合并待办 | 移到本手册顶部，同步验证第 07 至 09 项 |
| `b34825c` | 前端 49938531265、Beta 49938531297、构建 49938531186 均通过 | 第 06 至 09 项完成，继续补充虚拟媒体通道 |
| `fe940ec` | Beta 49957230265、构建 49957230243 均通过。模拟来电覆盖 PCMA 双向转发、媒体端口归属和第二次握手期间挂断 | 核对设备登录后进行第 10 至 15 项 |
| `9d2bd2d` | 前端 49962298092、Beta 49962298109、构建 49962298189 均通过。Actions 列出 `pkg-arm64` 制品 17075875161，未部署 | 检查通话中的保活和断流 |
| `bff2cba` | 前端 49967298571、Beta 49967298632、构建 49967298672 均通过。Actions 列出 `pkg-arm64` 制品 17077777204，未部署 | 检查来电邀请和离线取页 |
| `2efe755` | 前端 49971557305、构建 49971557205 通过。Beta 49971557220 中已有的重启后消息回执测试收到负回执 | 在测试中等待每次接收就绪，并保留跨会话拒绝断言。生产超时不变 |
| `56a59bf` | 构建 49982039890 通过。Beta 49982039884 中重启回归通过，重复 Info 测试收到负回执 | 将内容校验与超时测试的时间窗口分开，记录出错的模拟请求编号 |
| `42cbf29` | 前端 49990830901、Beta 49990830761、构建 49990830885 均通过。Actions 列出 `pkg-arm64` 制品 17087427280，未部署 | 第 09d 至 09f 项完成，检查原生来电身份和混合编码 |
| `86939d8` | Beta 50000572730、构建 50000572694 均通过。Actions 列出 `pkg-arm64` 制品 17091892194，未部署 | 第 09g 项完成，检查不兼容的分机应答 |
| `90417d3` | Beta 50005422081、构建 50005422135 均通过。Actions 列出 `pkg-arm64` 制品 17094680502，未部署 | 第 09h 项完成，检查来电在响铃前被拒的情况 |
| `e0c448be` | 前端 50014951764、Beta 50014951631、构建 50014951687 均通过。Actions 列出 `pkg-arm64` 制品 17098286226，未部署 | 第 09i 项完成，检查收件保活与自动补收 |
| `532ff090` | Beta 50039335943 通过。构建 50039335983 中来电归属测试的原连接确认失败，1 秒时限包含建库和创建证书 | 将测试准备工作移到计时前，保留事务、原时限与归属检查，重新跑构建 |
| `8cb52a11` | 前端 50044863544 通过。Beta 50044863286 和构建 50044863437 的源码检查仍要求旧的离线事务返回值和提示计数器 | 更新检查，验证提交顺序和续取条件 |
| `ce0eb167` | Beta 50046541145 通过。构建 50046541077 中，来电通知的超时回执先于 Inform 到达 | 测试按请求编号核对两条回执和 Inform，保留迟到确认无法恢复过期通知的检查 |
| `1d97f575` | 前端 50050498206、Beta 50050498209、构建 50050498197 均通过 | 补充无人接听与接听排队的并发测试 |
| `60e90b2e` | Beta 50055335830、构建 50055335864 均通过，未部署 | 第 09n 项完成，验证长轮询的空闲等待时间 |
| `ebadd367` | Beta 50092650764、构建 50092650977 均通过。Actions 列出 `pkg-arm64` 制品 17134853089，未部署 | 第 09 项软件清单完成。继续准备 11 和 15 的隔离验证，设备验收暂停 |
| `4d3098f5` | Beta 50106327885、构建 50106327807 均通过。Actions 列出 `pkg-arm64` 制品 17142635208，未部署 | 模拟响铃时断线，重连后补收短信、接听同编号新来电并双向转发。打包后逐文件回读验证通过。设备验收暂停 |
| `ab00e2b1` | Beta 50119715025、构建 50119715023 均通过 | 外呼 A 通过隔离验证，未部署 |
| `7f48e2f1` | Beta 50123827015 的 Common 回归 248 项通过，异常消息测试 1 项因回执先后顺序失败 | 91 号通知独立超时与 92 号异常消息均须拒绝。后续测试分别验证两个编号和拒绝结果，保留原时限、零入库与零事件检查 |
| `15abdd32` | 前端 50128270735、Beta 50128271084、构建 50128270746 均通过 | 手动外呼 B 至 D 通过隔离验证。已确认异常消息回归通过。未部署、未拨打真实号码 |
| `ab789e57` | Beta 50180937872、构建 50180937785 均通过 | 分机发起、逐次确认、取消和挂断通过回环验证 |
| `671fb99f` | 前端 50182834761、Beta 50182834665、构建 50182834698 均通过。Actions 列出 `pkg-arm64` 制品 17177237698，未部署 | 分机确认界面和账号层组合验证通过。继续验证分机丢失应答、未回 ACK 及迟到 ACK |
| `96a3a183` | Beta 50187814091、构建 50187814095 均通过。已校验并部署 `pkg-arm64` 17177569661 的 29 个文件。主服务健康检查 200，自动重启 0 次，辅助服务未重启，数据库检查通过 | 分机应答重传、未回 ACK 和迟到 ACK 通过隔离验证。实卡和托管验收继续进行 |
| `96a3a183` 现场配置 | 物理地址用作证书名时返回主机名错误 62。按 Rindt `aeb14f7` 区分证书服务名和拨号地址，使用原根证书验证两个端点的证书链和精确 SAN。两端均在 TLS 后约 2 秒发来 23 字节问候，备用端点还完成了双向问候 | 安装模板与原线路同一事务由版本 1 升到 2。每份增加两个 `tls_server_name` 和一个 `server_hello`，其余配置逐字节一致。账号关联保留，运行租约和未完成登录均为 0。未提交 SDK 登录或业务变更 |
| `63f949a7` | 前端 50222215170、Beta 50222215093 的后端回归通过。构建 50222215190 的浏览器报告为 34 项通过、2 项失败。新增来电测试通过，两个外呼切线测试发现旧确认框残留 | 修正测试页同级组件重复的 React key，与正式页保持一致。保留切线清空断言 |
| `3eebf774` | 前端 50225713466、Beta 50225713340、构建 50225713293 均通过。切线测试修正后通过，未单独部署 | 第 09p 项完成，来电实测见第 14 项 |
| `171c27a0` | 前端 50241292927、Beta 50241292917、构建 50241293112 均通过。无忧行配置和连接状态随选中线路显示。eSIM 切换前检查和切换后回读只查卡状态，跳过额外的基带查询 | 410 已部署 `pkg-arm64` 17202028427。核对 29 个文件，健康检查、首页和 SIM 页面资源返回 200。服务自动重启 0 次，数据库检查通过，原线路和模板均保留版本 2。实机切卡和接收验收待进行 |
| `ff158ade` | Beta 50292695068、构建 50292695031 均通过。TCP 接通后区分 TLS 时限与其他收发时限。已核对 ARM64 制品 17224507787 及清单内 29 个文件 | 410 只读复查时仍为 `171c27a0`。一个原生账号，运行租约和收件记录均为 0。线路和模板均已配置两个证书服务名及先发问候，未配置独立保活、断线清理、自动重连或通话媒体，来电控制关闭 |
| `d5f1dfa0` | Beta 50305822125、构建 50305822423 均通过 | 9 条合成线路在同库中独立收件，通过 09q。未在真实号码上发起通信 |
| `473830df` | 前端 50314829896、Beta 50314829740、构建 50314830250 均通过。已核对 ARM64 制品 17234808167 和清单内 29 个文件 | 五页签、收件箱、Trunk 草稿和线路设置通过模拟验收。410 仍运行 `171c27a0`，一个运行租约和一个未释放的收件任务，进程除管理端口外已建立的 TCP 连接为 0，短信和当前版本补收游标均为 0。未停止任务或覆盖服务，待收集管理页诊断 |
| `ca2acf60` | 前端 50327134221、Beta 50327134363 通过。构建 50327134207 的双架构打包成功，ARM64 制品 17239664274 核对 29 个文件。独立回归的 IM 测试中，正文 93 收到拒绝回执 | 原用例给独立正文入库和等待过期的提示各 100 毫秒。测试调整到 1 秒，新增提示到期前不得结束、随后重复提示仍须被拒的检查。保留原运行时限。未部署 |
| `653e703a` | Beta 50333242176 通过，构建 50333242005 双架构打包成功。取消后读取剩余数据时，原测试把任何数据包均视为业务重发 | 已覆盖首次启动认证过期、交接总时限中断时的阶段提示。后续测试复用只读检查，仅接受空轮询及控制帧，拒绝任何业务重发或注销 |
| `261b94aa` | Beta 50338639807 和构建 50338639673 均通过。ARM64 制品 17246667023 已核对 GitHub 摘要、ZIP 校验、内部清单及架构 | 410 已暂存安装包，设备端 29 项校验通过，新程序能读取原 ModemManager 配置。数据库检查正常，管理服务健康，原进程仍运行。一个接收任务尚未释放，管理端口外已建立的 TCP 连接为 0，无忧行短信投影和补收游标均为 0。尚未启动新服务或发起新登录 |
| `261b94aa` 实机 | 早前 SSH 断线对应服务端认证前超时。通过 PuTTY 交互会话部署，旧进程正常清理，升级前后核对账号、配置和历史数据。整机重启后启动标识已变，运行文件和网页摘要匹配，服务自动重启 0 次，数据库检查通过 | 开机后一次接收尝试未取得 Router 地址分配，未到 SDK 登录。检查时存在一个未释放任务，管理端口外的已建立 TCP 连接和无忧行短信记录均为 0 |

| 版本 | GitHub Actions 与制品 | 设备结果 |
| --- | --- | --- |
| `c1d50882`、`523f708d` | `523f708d` 前端 50441300916、Beta 50441300877、构建 50441300833 均通过。已核验 ARM64 制品 17290533638 并部署 | 410 一次接收测试耗时 2.97 秒，明确收到 `jegotrip_router_assignment_declined`。暂停状态已持久化，运行租约已自动释放。旧账号有完整绑定号码，没有可恢复的完整登录名 |
| `057b4f47` | Beta 50450871557、构建 50450871611 均通过。已核验 ARM64 制品 17295291023 并部署。服务端先发问候模式补齐服务域、请求标识及回执匹配 | 同一设备的无账号检查取得有效节点，但新版接收测试仍在 2.57 秒后收到地址分配拒绝，不表明 SDK 登录或托管注册成功。没有更改远端业务 |
| `550c413f`、`e43cf9d1` | 前端 50459176587、修正测试后的 Beta 50460322540 和构建 50460322536 均通过。410 部署 ARM64 制品 17299106026，已核对 29 个文件 | 2026-12-19 08:21:44 UTC，一次接收测试约 3.93 秒后返回 `app_account_backend_unavailable`，没有精确启动阶段。未更换账号或修改运营商业务。先在本机完成不回显的密码输入，再启动校验主机指纹的 PuTTY，可避免 SSH 认证前等待超时 |
| `7d02e9a7` | 前端 50501719344、Beta 50501719434、构建 50501719343 通过。ARM64 制品 17316125373，核对 29 个文件并部署。电脑端核对健康检查、首页、两个入口脚本与 SIM 页面脚本，服务重启计数为 0。配置、账号、历史和辅助进程均保留 | 2026-12-19 15:26:28 UTC，服务启动后按保存的意愿执行一次接收。已提交初始配置请求，未取得可交付的响应：`Bootstrap / AppConfig / jegotrip_config_response_closed`。这只表明本地接收任务的事件队列关闭，不足以认定服务端拒绝。未到 SDK 登录。租约、活动收件任务均已释放；未再手动提交 |
| `b9e123eb` | 前端 50506671335、Beta 50506671331、构建 50506671391 均通过。ARM64 制品 17317996672 部署、文件清单、电脑端网页资源和健康检查已核对。数据库检查通过，原设置和辅助进程保留 | 设备日志 2026-12-19 16:14:43 UTC，自动接收已进入 SDK 登录，收到不可接受的登录结果。线路状态自动变为 `blocked`，运行租约、收件任务、未完成登录和活动通话均为 0。未强制登录或更换设备身份 |
| `7a76e0f6` | 前端 50511839618、Beta 50511839339、构建 50511839341 均通过。ARM64 制品 17319672244 校验包摘要、29 个文件和架构后部署。核对运行文件、电脑端首页、两个入口脚本、SIM 页面脚本及数据库，主服务 active，自动重启次数 0 | 部署后确认原线路仍为 `blocked`，没有自动发出登录请求。未改账号、模板、服务配置、历史、网络或基带。下一步请用户确认此号码仍已开通托管且手机端不在同时接收，再从原线路手动恢复一次，检查实际登录及注册结果，不重建线路 |

IMS 与 Trunk 下的「IMS 承载适配器能力（只读）」「实际注册与恢复依据」「基带原生 IMS 观测（历史样本，非主机就绪）」暂时保留，等待用户决定。

## 1. 已验证的软件状态

| 主题 | 状态 | 验证方式 |
| --- | --- | --- |
| 原生 Router/SARC/Common actor（默认 ARC 运行时选择） | 已验证 | 两个 GitHub Actions 工作流成功 + 官方 artifact digest/ZIP CRC/精确测试名 |
| `getAppConfigs` bootstrap handoff（独立 incarnation，源 actor 先 Join 释放再拨目的地） | 已验证 | 同上（真实双连接 Router/Common 对端） |
| 存储配置自动装配（`router_common` + `bootstrap_via_router`） | 已验证 | 同上 + App 登录模板 bind 测试 |
| 真实 `current_user_uri` 派生（= 匹配 loginSession 的规范化身份） | 已验证 | 账号级端到端测试断言线上 `current_user_uri` |
| 默认 `#SipGateway` 托管对象 | 已验证 | 同一测试断言嵌套 `updateStatus` 请求的 `id` |
| `mainAccountServer`/`mainAccount` 捕获与拒绝策略 | 已验证 | `rpc_login`/`arc_session` 回归 |
| `AccountAlive` 通道分类（Absent/Disabled/Unsupported，disable 哨兵字面量） | 已验证 | `runtime_provision` 回归 |
| `Sip.MessageGw.Oid` 原 scope 内缓存（不透明、有界、零化） | 已验证 | `rpc_incoming` 回归 |
| 账号级托管闭环：登录→自动注册→`Sip.Request` 短信落库→原 DIRECT ACK→注销→logout→stopped | 已验证 | `runtime_backend::common_tests` 账号级端到端测试 |

最近一次包含上述全部内容且两工作流 + 官方制品审计通过的源码提交见
`.local/jegotrip/native-integration-20261031/ci-*-status.json` 与
`.local/jegotrip/verified-native-*.json`（本地私有证据目录）。每次提交的 run id、
artifact SHA-256、精确测试数与失败证据都保留在 `.local/jegotrip/`。

## 1.1 保持原 UUID 的已授信复用（a1ad162 软件已验证，实网未验收）

`a1ad16211a42c7262d8b3f509a5d7911bba57900` 的 Build-Release（41848076386）和 Validate Beta Refactor（41848076643）均成功；官方 digest/CRC、每工作流1282项精确 provider 回归和原桌面/手机界面用例已核验。该结果是软件门禁，不是手机授信真实复用或完整收件验收；该轮没有部署410。后续补丁仍必须通过自身SHA的门禁，不能借用本条旧结果。

- `intent=reuse_hosting`：明确指定本人手机36位App UUID，保持同账号/号码绑定；不 enroll、不请求 VTD、不使用旧 enrollId、不自动更换到另一 canonical UUID。本次 getCallStatus 明确认可且业务已开才继续。
- `intent=enable_trusted_hosting`：同一已授信复用策略，另有明确的业务开启同意。phone/SIP及原生模板校验后再次查询；开启后认可码和业务读回都必须通过。
- 不使用历史 DeviceTrustObservation 当许可。授信变化/未知/拒绝在创建或启动接收器前停止，业务或同步不确定请求不重放。
- 可选原 `device/v1/sync` 报告仅使用安装侧明确配置的本人手机真实资料。设备目标固定为该原App UUID，userId源于本次原accountid字段；未知push/硬件字段不制造。同步接受或localCsForward不是SDK/收件ready。
- 原SDK设备标识、phone token、TLS、原账号/收件ACK与stop→logoutSession→Join边界不改变。模拟覆盖的是已支持子集，不证明手机授权已实际迁移、原生通信全部实现或收件及时。

用户提供同一时间只有一个设备授信的规则，本轮按此保护，不写新的VTD或取消手机认可。SDK another-device-logined / same-device-login分支属于另一个会话层，不能当VTD服务器唯一键证据。

## 1.2 手机原始备份的本地 UUID 读取（历史工具，非当前新建线路流程）

旧版高级表单支持从原始 `setting_power.xml`、可读 `device.dat` 或离线脚本的 UUID-only JSON 在本地填入 App UUID。普通 root ZIP 由 `scripts/jegotrip_backup_identity.py` 在内存读取，检查来源一致性、资源界限和选定成员 CRC，不恢复、不上传，不导出密码/token/缓存授信。当前新建线路只提供可选的手机报告核对和必要认证。

读取不自动保存或登录，清除登录同意；已有标识仍走原 CAS、确认和占用保护。SBA1 / v1::: 数据明确作为不可直接读的封装拒绝，不猜密钥、UUID、接收 namespace 或授信。异步读取在取消、手工更改、目标切换及关闭后失效。

详见 [手机备份读取说明](JEGOTRIP_PHONE_BACKUP_IMPORT.md)。这批新增界面与解析用例须自身两Actions/官方制品验证；不代表已经读出本轮加密备份、复用真实授权或补齐离线取件/媒体。

## 1.3 原生离线积压事务消费（本轮新增，须自身验证）

使用 Router/Common 和 `native_receivers` 时，可在 `runtime.profile` 中设置 `idle_poll_timeout_ms`，取值为 1000 至 60000 毫秒，且不得小于 `rpc_timeout_ms`。省略时沿用原 RPC 时限。仅在托管注册成功后对定时发起的空批次生效，等待从首次提交开始计时。主动唤醒、来电、带回执的批次、离线取件和注销继续使用原时限。空闲保活和定时检查都不会刷新已发请求的截止时间。

安装侧显式 `profile.offline_reception=true` 接入原连接的 `moreOfflineMessages / getOfflineMessages`，保持本次 native UID/selector/token 与原 receiver 绑定。原包、已支持 SMS、通知/事件和64位游标同事务提交后才取下一页；未知格式隔离、不推进，旧 schema/行 ID/自增水位与删除/重放边界保留。默认关闭，不替旧模板猜对象、域或媒体，不自动修改410。

详见 [原生离线积压](JEGOTRIP_NATIVE_OFFLINE_INBOX.md)。0c4c1c4已完成该积压软件的自身双Actions/正式制品验证，仍不是实网或完整SDK验收。

### 显式 ClientEx 控制子集

安装侧 `profile.client_ex=true` 在旧精确绑定模式下仅复用原 `incoming.object_id/domain`；默认false、旧JSON省略false，不从字符串猜绑定，也不把DIRECT与batch的原域策略合并。登录前只能捕获该绑定DATA，匹配本次ARC登录后才从其返回token激活dispatcher，避免同批登录/踢线竞态。后续显式native接收模式见下节。

- `checkAlive.ClientEx.Client` 的请求无业务参数，结果为bool/u32/footer；独立AccountAlive注册未接入，当前只返回false/0，不能由SDK登录或HostingAck造正向Alive。
- `notifyCalls.ClientEx.Client` 保留完整64位标记，空map只合并为原swap唤醒，不是SMS/来电，也不重开原RPC/TLS截止。非空map依赖未实现的SDK/OEM通知hooks，明确拒绝而非吞成成功。
- `notifyDisconnect.ClientEx.Client` 核对**本次ARC token**，不是App/phone token。匹配的撤销先锁存在原scope；回复失败、取消、队列满及关闭都保留 `app_account_session_revoked`，禁止自动重连争抢另一设备。只由owning actor有界尝试原控制回复，真正Join/fence仍须完成，SMS历史保持。
- DIRECT控制回包不完成原SMS票据；batch控制result仅排队，不当peer ACK，撤销后不另发新poll补造回执。前端只显示固定中文说明，不反射原reason/token。

原默认/动态接收器、AccountAlive端点/信任/注册及续保、非空通知hooks、媒体与真实授信/收件仍分开验收。**本子集在38ae8d7自身两个Actions/正式制品已验证：各1339 provider（保留原1309+新30）、26HTTP、82前端单元/4浏览器/12图，以及两个ABI完整包摘要/全CRC/全部成员SHA均核。** 首76532bd两个工作流的原Common bootstrap栈溢出已由仅两源路径堆委派修复，旧同名断言通过；不改变测试栈/超时、不删除失败制品。新源码仍须自己的SHA门禁，不能借此历史结果。最新剩余项见[当前交接](HANDOFF.md)。

## 1.4 原生未限定接收器与即时媒体撤销（a1c6d88软件已验证）

`a1c6d88061808c37b101899c8c9dbc5815b76308`：Build43358440268 / Beta43358440285均success。各1370精确provider回归（原1339逐字保留、新28接收+3媒体）、26HTTP、原registry/Trunk/通知/DNS/矩阵，以及82前端单元/4浏览器/12图、自身SHA/run和官方digest/全ZIP CRC已核；ARM64/AMD64包各29成员/20前端文件的全部SHA、meta、ELF及摘要已核，未执行/部署。

- 安装侧可显式给 `profile.native_receivers: {}`，使用原空deny-list DIRECT策略；不配置仍保留旧模板。仅原Router/Common，不能混用旧incoming/call_incoming。
- 精确本地`MessageReceiver/Sip.Request`和`CallClientEx`在匹配login后同步激活，覆盖同批首包；DIRECT域过滤独立于已认证batch本地对象表。不接受facet/adapter/cloud限定引用，不把App UUID/DomainName/出站域伪造成接收域。
- 早到短信只在原HostingPending的16条/1MiB队列内等原HostingAck，不提前入库/通知/ACK，不重开期限。后续继续原事务与去重/删除/回执规则；单一接收域记NULL，native离线cursor另有上下文标记，不回填或混用历史。
- 接收器存在不意味着call-control、媒体或独立Alive就绪。匹配本次token的会话撤销同步媒体IO门、立即唤醒等待器，已持有/迟到的正向结果不恢复媒体；无需等待终止控制回包或物理EOF，也不伪造远端release确认。
- 首cdbbe02的Build成功，Beta一新增测试因两套夹具的selector预期混用而失败。helper改为分别严格核对各自原值，不删除UID/token/selector/ACK断言、不提高栈或时间预算；同名用例及新增媒体用例在a1两工作流均过。失败官方ZIP/digest/CRC/log/annotations与元数据限流重试记录均保留。

独立Alive仍待原生传输、端点来源及注册/续保装配。历史SDK日志的stcp路径不等价于主连接登录或RouterClient.TlsOnly，不把它改写成猜测的ARC/TLS地址，不由历史成功造本次checkAlive正向。动态限定引用、非空SDK/OEM通知hooks、剩余媒体和真实授信/SMS/通话/时延仍未完整验收。证据在`.local/jegotrip/native-hosting-20261113/`与`.local/jegotrip/verified-native-a1c6d88.json`；最新入口为[当前交接](HANDOFF.md)。

## 1.5 本地SDK接收准备与远端呼转分离（2b8555a软件已验证）

`intent=prepare_local_receiver`是独立、非默认操作，不是旧复用失败后的自动回退。实际8.9.4的`JustalkManager.login/updateStatus`使用电话token/SIP资料，并在SDK登录成功后注册status4；App的`cs_forward`呼转状态不是本地接收器运行状态，某个UI回调中的VoIP status0也不是通用SDK门禁。

- 必须明确选择本人原App UUID、同账号/号码并同意操作；仍用原严格身份/并发租约，不能自动生成、替换或借用另一canonical身份。
- 当前已有设备查询（原空运营商token后备请求）必须返回exact1，才请求当前电话token/SIP资料；原资料缺失/畸形、HTTP或原生模板无效均停止，随后再次查询设备，变化/未知仍停止。
- `getCallStatus`在本操作中保留为独立呼转观察，返回2/关闭不被改成1，也不冒充SDK结果；协议/HTTP失败仍停止。代码不enroll、不发送设备报告、不调用业务开关，即使安装模板含这些可选项。
- 完成仅表示本地账号准备完成；可按显式选项启动SDK，但就绪仍必须来自原登录/网关注册ACK及正确接收器。关闭时仍status3注销、logoutSession和真正Join；不因准备完成宣称短信、来电或媒体已可用。
- 旧`reuse_hosting/enable_trusted_hosting`的远端业务门禁与行为保持。新增观察带`purpose=local_receiver`，旧记录不回填、2KiB限制和原SDK撤销边界不变。

本轮代码`2b8555acc03319cacd1055f15e9a8ae7ed1ad448`已由自身Build43563389936 / Beta43563389938和官方双ABI制品验证：各1446 provider（1418旧+28新）、29HTTP（26旧+3新）、90前端单元/6浏览器/14图；239本机静态通过。旧行为断言/预算保留，两个源码清单期望扩展为新模式及共用严格身份守卫。首a23的唯一新增夹具前置enroll误配已修，失败ZIP/CRC/digest/日志/注解保留并由同名双CI通过关闭。

410已单次核心升级到本SHA，当前原UUID/同账号的首次本地准备取得电话资料、创建native账号，随后原生连接断开，尚未收件。已只停止此失败运行并验证lease释放，保留账号和原失败attempt；没有开启呼转、同步设备或新授信。独立无凭据TLS诊断发现配置Router的CA链可通过而SAN名称校验不通过，仍需正确身份绑定/原生阶段诊断，不能关闭校验或从证书猜地址。完整通知、独立Alive、动态通话/媒体和真实接收验收仍在当前目标中，本节不是整体完成。

## 1.6 原生启动分层观察（818d139软件已验证）

原Router连接、TLS、控制注册、逻辑通道与Common准备的错误原来最终可能合并为`app_account_disconnected`。新增`startup_failure`只保存首个固定阶段/错误码，区分原bootstrap与账号连接，不输出URL、证书、token、UUID或原始异常；整体超时只标记启动流程，不能凭它猜TLS/SAN根因。

同一owner与同一物理scope才可记录/读回，原scope关闭后允许读取失败历史，但它不能建立IO、续期、授予接收或恢复媒体。停止后的普通账号投影不回填旧观察。前端固定字典对未知/畸形/原型属性输入只显示未知，不回显私有字符串，也不触发登录、SDK重试或业务写入。没有观察不代表连接成功；TLS握手失败也不单独证明具体证书问题。

新增15项Rust、5项前端单元、1项桌面/手机浏览器回归，保留原1446 provider/29HTTP/90单元/6浏览器行为与预算。818自身Build43577807064/Beta43577807069各1461 provider/29HTTP、95单元/7浏览器/16图、双ABI各29成员/20www/meta/ELF与官方digest/全CRC均已核，246本机静态通过。cb6编译接线错误及919双Actions原Common bootstrap栈溢出均保留失败工件；818移除额外async/Result大future层，不提高栈/超时，同名回归通过后已正式关闭失败，配额403也已恢复。该诊断随df2核心部署，在一次新原生启动中真实观察到`bootstrap / router_tls / jegotrip_tls_handshake_failed`，随后只停止该失败运行并验证lease0；不重新App登录、不改TLS/业务，仍不代表SDK或收件成功。

## 1.7 原生默认 CallServerEx 装配（df2ef9d软件已验证，核心已部署）

显式`profile.native_call_control=true`复现当前ClientI上的未限定逻辑Agent；仅允许Router/Common的`native_receivers`，缺省false，与旧显式`call_control`数组互斥。旧非空id/domain及认证token保护保持，false省略的私有v1配置不改写历史。

匹配SDK登录才激活默认`#CallServerEx`，覆盖同批早到邀请。保持原完整call id、邀请ACK、pending RPC及owner/scope；存在性Inform只发原`RseEx.Info="Invited callId is exist?"`，不允许调用方替换。原邀请的`callServerEx.oid`仅供之后的Accept/Release，不从Inform回复猜路由；仅支持未限定id，endpoint/facet/adapter/cloud引用仍须独立实现，不能降成裸id或伪造domain。原只读链已核`604070→612690→607888→604524→613E2C→613140`与回调vtable字节。

新增24项Rust回归包含固定字段/范围、跨owner/scope、重复/拒绝/撤销、同批DIRECT、batch ACK门禁、真实Router/TLS/Common默认与per-call控制，以及有控制但缺媒体时仍不得answer-ready或制造来电历史。df2自身Build43580577473/Beta43580577469各1485 provider/29HTTP、95单元/7浏览器/16图及双ABI完整工件全核，254本机静态通过；旧断言/过滤器/预算保持，仅扩展一项精确能力清单并增加native必要条件断言。

410已仅核心升级到df2/PID127787，保留账号/原UUID、配置和历史，无备份。新代码能力未自动改成安装配置：当前仍无启用的native_call_control及媒体配置。本次只对保留账号做一次TLS分层启动，失败层已明确，按本次run_nonce守卫停止并独立确认native1/stopped/lease0、App attempt50/active0、SMS39/call0，部署进程已退出。前述两个Router的SAN code62探测是独立证据，实际TLS错误仍不能证明唯一根因；不关闭身份校验或猜authority。

**df2自身尚不含完整Accept参数/通话保活；后续5676的显式内置音频补充见1.8。其他媒体变体、动态信任/配置、独立Alive与通知及真实接听仍未完成，不是整体目标完成。** Alive默认180/启用夹到60..600、epoch wire时间与独立调度时钟已新增只读依据；Call keepAlive则来自另一CALL设置，尚未装配，不能混用。权威软件证据在`.local/jegotrip/goal-replication-20261114/native-call/`，部署/本次唯一启停在`deploy-native-df2ef9d/`。

## 1.8 原生内置音频 Accept 与通话保活（5676a6a软件已验证，未部署）

高级媒体配置可显式提供 `"native_lifecycle":{"session_timer_seconds":30}`；单位为秒，按原协议转成有符号32位可表示的毫秒，0关闭周期保活。此值是明确的部署侧Call设置，不是假定手机当前值，也不是AccountAlive间隔。缺省None时旧Accept与旧私有v1配置保持；只有`native_call_control`及受支持的明确媒体配置可启用。

该路径针对无外接CallI stream的内置单音频引擎：使用原SDP封装与协商payload，发送`mediaType=audio`、`keepAlive`及`SDK.IsNew=1`；不伪造IoT、crypto、直连地址或服务器认证。新增KeepAlive本地操作仍编码为原`inform.CallServerEx.CallEx`，不混淆首次存在性Inform；匹配Accept后才允许，使用原per-call对象、token和RPC关联，单pending，迟到结果不恢复已释放呼叫。

原Accept结果启动周期，真实MediaReady后通知保活任务发送一次`RseEx.AcceptDuration/RseEx.ConnDuration`毫秒耗时。部署实现使用单调elapsed避免壁钟回拨伪造负数；周期不因即时连接报告或一次RPC耗时重新开始，漏tick只合并、不突发补发。拥有者保留任务句柄；停止先撤销call/media资格，再按原RPC期限Join已有工作，不脱离、不重试未知结果。新增19项回归覆盖纯时钟、关联、配置和真实隔离Router/TLS/Common、独立Mpath/PCMA双向传输、负回执及挂断等待。5676a6a自身Build43588312755/Beta43588312821各1504 provider/29HTTP、95前端单元/7浏览器16图及双ABI完整官方工件已核，262本机静态通过；旧行为断言、工作流过滤器、标准栈/超时和依赖不变。首510两个Actions的7个新计时夹具提前丢弃RPC对象，原scope因此正确关闭；只保留`_rpc`变量到测试末尾，未放宽任何生产守卫或断言，同名双CI通过后关闭失败并保留原工件。该源码没有部署或再次进行Provider/SDK操作，410仍保留上一次df2。独立Alive、其他媒体/通信分支及真实收件验收仍未完成。

## 1.9 独立 AccountAlive 运行时（1d67e35软件已验证，未部署）

安装侧可选 `profile.account_alive` 包含 `allow_legacy_stcp`、`interval_seconds`（默认180；0关闭，启用范围60..600）及明确批准的 `endpoints:[{host,port}]`。只允许原Router/Common bootstrap与native接收器/ClientEx配置。返回引用必须为本次匹配bootstrap的单一未限定`AccountAlive:stcp`、host/port精确匹配；不把tls/其他引用降为stcp，不从SDK标识、DomainName或旧缓存猜端点。

**stcp的原seeded-XOR只是旧式封装，不是TLS认证。** `allow_legacy_stcp=false`会显示blocked且不打开DNS/TCP；缺省未配置保持原unsupported行为。代码/隔离测试支持这种兼容路径，不等于本次已获准对真实账号启用它。本轮不修改410、不重放SDK启动，也不改变原Router TLS/SAN校验。

原SDK登录的当前UID/selector/token、可选mainAccount经原ArcRpcSession私有绑定传入独立agent；只有其当前物理scope和匹配RPC结果才能变为registered。`checkAlive`返回配置的秒数并记录活动时间，不是服务器过期时刻；主连接和独立连接的回复均不制造SMS/来电就绪或poll hint。独立连接上的重复检查只回原缓存，不刷新活动期限；错误、部分帧、关闭或另一个agent不能恢复状态。

刷新保持原2×interval与6s..600s退避，同一健康socket保留编码状态/递增RPC序号，失败重连使用新物理scope而不重新登录主SDK。每个socket poll经过主/独立scope门，整个输入组先验证；主会话撤销或token/session错误使对应状态失效，不自动争抢重连。停止先禁止新注册，再取消独立IO并Join拥有的任务；没有编造unregisterAlive。新增31项Rust覆盖纯归属/配置/时序、真实隔离TCP/Common、同socket刷新/序号与cipher、同scope拒绝、异常/取消Join，以及匹配bootstrap→主SDK→独立注册/双侧checkAlive→stop/Join与未批准0连接；新增3单元/1浏览器展示状态与非TLS边界。1d67e35自身Build43609509067/Beta43609508998各1535 provider/29HTTP、98单元/8浏览器18图及双ABI完整正式工件已核，270本机静态通过。首4aef语法和ac9两个主DIRECT夹具漏`__magic`、一个length-first map期望错误均留证；仅补精确原字段/期望，未放宽主门禁或codec。异常/取消Join消费、同scope拒绝和同socket/cipher刷新4项新增覆盖也通过。下载超时保留partial、在副本续读同official ID并全digest/CRC校验后完成，未重跑CI。**本轮源码未部署，真实legacy许可仍未给予；原410 Router TLS身份、完整通知/R11及剩余媒体与实际收件仍需继续，不能据此完成整体目标。**

## 1.10 原App通信操作与持久防重放（46e47cd软件已验证，未部署）

显式`intent=communication`仅使用原App UUID、当前认证的本人账号/绑定号码和数据库安装revision；不隐式启动SDK、取电话token/SIP资料、enroll、设备报告或创建native账号。9种有界类型化操作分离Profile/PhoneService/来显/呼转状态查询、PhoneService/cs_forward/JegoM设置、原关闭呼转ACK与App会话退出。公共请求没有URL、token、授信或任意字段；配置只接受经原HTTP同源验证的相对端点，写请求必须安装侧批准及额外写同意。

- 原8.9.4证据区分`getProfile`的`body.list[0]`与`getCallStatus`；保留呼叫限制数字/国家代码和完整signed64 region ID（十进制字符串），不输出任意服务文本或未掩码来显号码。
- `queryShowPhoneInfo`原独立加密空体用于JegoM读回；setter的code0或本地输入状态不能冒充已确认的当前来显状态。普通请求和requestWithEncrypt逐操作保持。
- `closeVoipForward`只使用当前认证号码/区号，其原回调code0/body.cs_forward2记为该接口ACK，不混成getCallStatus1、不宣称托管已关闭。App logout的空体原请求只清本次App会话，不替代原native注销/logout/Join。
- owner、phase、原身份和配置CAS贯穿持久记录；写I/O前保存不确定状态。丢失响应/取消/accepted-unconfirmed不自动重放，即使换nonce也阻止同原设备的后续业务写，仍允许显式查询。原一次性版本恢复仅用于尚未写入的读请求。
- 带标签unit的Serde解码可能忽略额外字段，当前使用empty struct变体保留拒绝断言；公共版本抓取走原独立DNS/HTTPS边界，新确定性版本夹具仅在cfg(test)编译，生产路径、524288B界限、栈与超时不改。

`46e47cd1806068ed86e0eb08adb26bb6eef39de3`自身Build43626724729/Beta43626724712全success，各1563 provider/32HTTP、106单元/10浏览器22图和ARM64/AMD64各29成员20www的官方digest/全CRC/全部SHA/meta/ELF已核。282本机Python静态通过；8188/40546原4失败ZIP与日志、注解保留，同失败名双CI通过后关闭。权威私有证据`communication-apis/SOFTWARE_VERIFIED_46e47cd.json`、`verified-native-46e47cd.json`。**这是9操作的软件验证，不是全部R11、完整SDK、实网接收、来电或媒体验收；未部署，也未执行真实业务写。** Message/Invite延迟原票据关联、call/platform通知、其余适用发送/外呼/动态媒体和可信Router及410验收仍须继续；既有安全默认拒绝不等于这些剩余功能完成。

## 1.11 原ringing来电渠道通知（e20cea8软件已验证，未部署）

显式`call_media.call_notifications=true`仅打开原来电的第三方通知计划，不修改SDK登录、邀请ACK、Inform/Accept、媒体或托管业务。匹配原邀请与Inform后进入ringing才捕获Call规则和渠道，使用原HistoryTicket/通话token、line/run/revision的独立任务表；不伪造短信行或modem身份，不从Notify.CallId推测路由。受界模板保留原CallRecord字段；来电规则/渠道快照及目的地fingerprint在发送前再核，同渠道与SMS互斥并共享原4发送槽。Call队列新增512项/4MiB及固定最多30s窗口，旧SMS队列/TTL/5次显式失败策略不变。

接听排队、结束、删除、撤销、配置或原run变化会停止原任务；已sending结果不确定，保留uncertain、不另起nonce重发。只有原call的真实worker持有原ticket并按固定deadline运行，scope撤销先取消再Join，不以abort/detach假报清理。API仅输出任务/原通话记录id和有限结果；界面按原账号隔离，不反射渠道私值，明确渠道已送达不等于电话已接听或媒体可用。该软件也不构成原Message/Invite的IM/deferred业务消费者，不把这个独立转发组件当完整R05/R09终点。

`e20cea8fdb2e40fe53b1ebdad44f2936de2ca776`自身Build43640096342/Beta43640096297全success，各1579精确provider/34HTTP、原通知服务＋8新计划回归、110unit/11browser24图及双ABI官方digest/ZIP全CRC/29成员20www全SHA/meta1.1.5/ELF已核，293本机Python静态通过。首d216的6编译问题与frontend2错误/2warnings，bba唯一新expansion夹具在config前置即超128KiB，全部失败officialartifact/CRC/digest/log/annotations保留；后者仅把输入改为120000B仍超原输出128KiB，不削断言、生产边界或栈/超时。权威私有`call-notifications/SOFTWARE_VERIFIED_e20cea8.json`、`verified-native-e20cea8.json`。**未部署、未实际外发通知、未操作410/Provider/SDK/手机。** 完整Message/Invite关联、其他通信/动态媒体/可信Router与实际SMS、接听、双向媒体及stop及时性仍须继续。

## 1.12 原 Invite 业务消费与延迟回执（b6b2e71软件已验证，未部署）

安装侧显式`profile.native_receivers.invite_notifications={"timeout_ms":3000}`选择有界本地等待策略（100..30000ms，并非猜测的SDK固定计时）。必须已有原Common/native接收器、ClientEx、native CallServerEx和完整独立call_media；缺省不装，原已识别但未安装消费者的NACK行为保持。Message仍未安装IM消费者，不把它转成Sip.Request短信、空map hint或来电。

原静态链`600E5C→5FF60C`以通知ID查既有call容器+16；`612690`将原onInvited完整BE64 ID存入该槽。因此相等位仅作为**同owner/scope的原通话查找键**，不是新通话、路由、接听或媒体授权。`Notify.CallId/Caller`只保留有界私有DATA与fingerprint，绝不覆盖原邀请peer/oid/SDP。真正的消费必须等匹配Inform、本地来电指示、原CallControlTicket与同run/revision/history token事务关联提交；仅该私有消费凭证可确认原claim。

DIRECT和batch原回复票据分别保留，首次deadline不随duplicate延长；同通知ID聚合异步holder且不重复消费。新增64组、256holder、1MiB含inflight DATA界限，拒绝压力或冲突不遗忘原关联。队列空闲切换和新准入在同锁下提交，避免退出worker留下待处理holder。取消/配置变化/通话或会话撤销禁止正向IO，原owner任务保留并Join；不abort/detach、换nonce或重登录补造成功。batchQueued不是已送达，正向结果保持claim/期限直至原结果epoch获确认，未知结果不替换为新请求。没有新增notifyEnd出站RPC。

新可选`sdk_invite_notification=consumed`只说明原Invite本地消费历史；UI通过已有认证、no-store通话列表只读获取，16行/有限字典/按账号隔离，不输出私有通知ID/Caller/SDP，不宣称渠道已送达、来电已接听、媒体或设备授信成功。

`b6b2e71f0ba166c9dfd5eff4f0e238737e18b46e`自身Build43679425165/Beta43679425171均success，各1638精确provider（旧1579＋59新：28协议/claim、13队列、5SQLite、7真实隔离Common账号、5通话存活、1startup描述符）、36HTTP、113单元/12浏览器26图及双ABI官方digest/全ZIPCRC/各29成员20www全SHA/meta1.1.5/ELF已核，309本机Python静态过。首5e编译/lint、e6/15/dc的同一个旧Common bootstrap标准栈失败保留；最终通过生产入口堆持有启动状态而非增栈/改旧测试解决。4ab新batch夹具把原incarnation9误写99、d461新HTTP夹具把既有200空列表误期望503均仅修新夹具，所有原保护断言保持并由本SHA同名通过。12个失败run的工件/摘要/CRC/日志/注解保留，权威私有`business-notifications/SOFTWARE_VERIFIED_b6b2e71.json`。**未部署、没有410/Provider/SDK/手机或真实通知动作；完整Message IM/其他通信媒体/可信Router和实网验收仍必须继续，不能以此完成整体目标。**

## 1.13 原在线 IM 消费与原 Message/MoreMessage 回执（61c2691软件已验证，未部署）

显式`profile.native_receivers.im_messages={"notification_timeout_ms":3000}`启用原AutoRecv0在线路径，须原Router/Common/native接收器和ClientEx，不要求通话或媒体配置。100..30000ms为本地等待策略，不是假定SDK计时；缺省None省略，未安装仍保留旧NACK。只从本次匹配ARC登录取UID/selector、原token与owner/scope，Box/signed64 MsgIdx、通知ID、App UUID和SMS离线cursor均不混用，不从消息拼端点或替换路由。

- 原`Message.MoreMessage`保留两BE64、sender/type/content及附件/参数两map。仅Text/System.Text按原有界JSON读取text及私有metadata，未知/畸形类型不当SMS文字。附件私有BLOB有界存储，不按服务端tag写文件路径或自动打开。
- 独立`app_voice_im_messages`验证当前run/revision/身份，文本、原DATA和`im.received`事件同事务提交后才产生不可序列化的消费凭证；原DIRECT/batch票据才能据此完成。精确重复幂等，同Box/index变更内容拒绝。删除清私有内容但保留去重回执，不因合法重放恢复文字或再发事件。
- `Notify.Command=Message`必须本次ARC token与精确三键，通知ID只关联同原Box/index的实际持久消费。早包必须等待原HostingAck；首次未消费deadline不随重复延长。已消费holder只可在新的原RPC自身期限答复，过期未消费请求不得被后来正文复活。Invite对应补充同样保留原live CallControlTicket、history/claim与取消门，旧已过期票据别名不能续期。
- 64关联组、256holder、1MiB及16早包预算包含等待IO的DATA；停止/会话撤销先退消费资格，拥有的账号consumer/actor任务真正Join。batchQueued仍不是peerACK，原结果epoch确认前保留凭证/期限，取消或未知positive不盲目重放。测试只在隔离对端发出ACK后再通过同原连接DIRECT回合确认actor已处理，不能把peer写ACK当注销/Join已可完成。
- 认证no-store `GET /api/non-3gpp/accounts/{line_id}/im-messages`（limit1..128）及认证`DELETE .../im-messages/{message_id}`仅管理本地记录。UI16行、完整signed64索引字符串、已知字段/按账号隔离；丢删除响应只读取核实不自动重放。IM本地消费不等于运营商SMS、服务端已读、渠道送达、通话/媒体或设备授信。

`61c26918febb84d1f270b58e187af8b4c1ae1aab`自身Build43700963276/Beta43700963292全success，各1705精确provider（原1669＋36新）、39HTTP、117unit/13browser28图与ARM64/AMD64各29成员20www的官方digest/全ZIPCRC/全部成员SHA/meta1.1.5/ELF183/62已核，332本机Python静态通过；无本机Rust/JS/编译peer执行。原e30新batch停止时序失败、d3新局部binding遮蔽helper的四失败run及全部日志/摘要/CRC/注解保留，同名断言已通过，未增栈/超时/依赖或删旧断言。私有权威`im-runtime/SOFTWARE_VERIFIED_61c2691.json`、`verified-native-61c2691.json`与`PROGRESS_IM_RUNTIME_61c2691.json`。原DATA/Text前置9dd/ccee及Invite SQLite移出IO门23d也各自有双Actions/正式工件证据。

**在线IM组件验证不等于完整复制或收件成功。** AutoRecv1 refresh/status/per-box基线/gap10/连续消费后明确策略setRead、持久通知关联/长期压力/重启与更多消息类型、IM渠道/平台hook、其余通信与动态媒体、可信Router及410实际SMS/接听/双向媒体/真实停止Join与时延仍须继续。该源码没有部署或任何新的Provider/SDK/手机/真实通知操作，已装410仍仅引用历史df2/stopped。

## 2.1 App HTTPS 的显式证书固定（`app2.cer`）

原 App 并未依赖公共 CA：`assets/app2.cer` 就是服务端叶子证书
（`CN=*.jegotrip.com.cn`，issuer `CN=Jegotrip`，序列号 `ba770f6aa86973eb`），
而服务端只下发这一张证书、不下发中间/根证书。因此部署配置可使用新可选项
`http.pinned_server_certificate_der_base64`：

- 与 `http.root_der_base64` **互斥**；提供后不再使用任何系统根证书；
- 只接受与该 DER **逐字节相同**的服务端证书，否则握手失败（`app_login_transport_failed`）；
- 该叶子是 **X.509 v1**（无扩展字段），现代 webpki 无法解析，因此还需同时提供
  `http.pinned_server_public_key_der_base64`（该证书的 PKCS#1 RSAPublicKey DER）；
  握手签名用 ring 按 RSA-PSS/PKCS#1 方案**真实验签**，不是“接受任意证书”；
- 缺少其中任意一项、两项同时给、或给根证书与 pin 同时给，均被配置校验拒绝；
- 这是安装侧显式给定的一张证书，不是默认值、不是 CA 推断。

设备上该证书需随部署私有配置提供；校验失败会在登录 attempt 上以
`app_login_transport_failed` 结束，不会伪造成功。

## 2.2 App 请求的版本门槛与**动态**版本值

真实服务在 `setVoip`（开启托管）会校验客户端 APP 版本：实测返回 `524`
（`msg` 提示升级到 8.9.8 及以上；当前 APK 字节为 `8.9.7.0`）。版本不在原 App 的 URL/
`setVoip` 请求体里（已核对 DEX 的 `HttpRequestUitls.main/withToken` 与 `setVoipCsState`），
所以部署侧提供**显式且可变**的插槽，取值为 `$APP_VERSION` 占位符。

### 2.2.1 版本值存在哪里（共享状态表）

版本号不是编译期常量，也不靠猜：它保存在数据库的共享状态表里（与其它共用信息同一张
key/value 表，`jegotrip_shared_state`，`name='app_version'`），一行记录 `value` / `source` /
`observed_at`：

- `source` 记录来源（`manual` 手工覆盖、`ios` App Store、`page` 官方页面、`store` 读自该表），
  便于运维判断这个值是谁写的；
- 首次运行时表为空 → 先按配置的来源拉取一次 → 写入该表 → **再**开始登录流程，因此第一次
  请求就带上真实版本；
- 数据库里已存在未过期（6 小时）的值时直接用，**不依赖网络**也能启动；过期后会尝试刷新，
  刷新失败仍沿用旧值（旧值好过没有值）。

### 2.2.2 来源与解析顺序

```jsonc
"app_version": "8.9.8.0",                                    // 静态/兜底值
"app_version_file": null, // 若改为绝对路径，须同时将 app_version 置为 null
"app_version_web_url": "https://www.jegotrip.cn/m/mobileIndex.html", // 官方页面
"app_version_ios_app_id": "1037589370",                      // iOS App Store 数字 id
"app_version_store": true,                                    // 允许写入共享状态表
// 实测结论：版本只通过请求头生效，query/body 都是错的（body 额外字段会让 csb/token 直接 400）
"extra_headers": [ { "name": "app-version", "value": "$APP_VERSION" } ],
"extra_query":   [],
"extra_body":    []
```

解析顺序：`app_version_file`（每次重读）→ 共享状态表 → iOS App Store → 官方页面 → `app_version`。

- **iOS 来源**：由 SimAdmin 自己拼 `https://itunes.apple.com/lookup?id=<数字id>&country=cn`，
  配置项只接受纯数字 id，不能填任意 URL；只取 `results[0].version` 且必须是 `8.x[.y[.z]]`
  的字面量，其它值（9.x、乱码、空结果）一律视为“没有值”；
- **官方页面**：仅 `https://*.jegotrip.cn/`、8 秒超时、不跟重定向、响应≤512KB，只提取页面中
  最大的 `8.x.y[.z]` 字面量；
- **不需要重新编译/重启**：改文件或 `PUT /api/jegotrip/config` 后，下一次登录立刻生效；
- 版本值与路径都受校验：版本仅数字与点且≤24字符，文件≤64字节；文件路径必须绝对、无 `.`/`..`；
  `app_version` 与 `app_version_file` 同时提供视为配置错误；
- 占位符解析不出来时该字段**不发送**，不会发出空版本号或默认值。

### 2.2.3 服务端说“版本过低”时怎么办

登录链路任一调用返回业务码 `524` 时：重新拉取一次版本（App Store → 官方页面）→ 写入共享
状态表 → 用新值**重放整个登录流程一次**（body/query/header 全部重新构造，签名/时间戳/nonce
也都是新的）→ 若仍为 `524` 则如实失败，不再重试。只重试一次，且只在拿到**不同**版本号时才
重放，避免对同一份配置反复打服务端。

**明确授信复用的额外边界**：如果该流程的设备同步或业务写入已经开始，则不因后来出现524重放整个流程，即使已得到另一版本号也不重发可能已生效的写入。仍保留原不确定结果，要求核对；只有写入之前的版本拒绝才可走上述一次刷新。

### 2.2.4 运维接口（不导出任何密钥）

```
GET  /api/jegotrip/app-version          # 当前存储值 + 来源 + 年龄 + 各来源是否已配置
PUT  /api/jegotrip/app-version          # {"version":"8.9.8.0"} 手工写入（source=manual）
POST /api/jegotrip/app-version/refresh  # 立即强制拉取一次并落库
```

返回体只有 `version` / `source` / `observed_at` / `stored_age_seconds` / `store_ttl_seconds`
与四个 `configured_*` 布尔值，不包含任何部署凭据。

`extra_query`/`extra_headers`/`extra_body` 仍受之前的限制：每个≤16项，name 仅字母数字/`-`/`_`，
value ≤256 且不含控制字符；`n_token`/`lang`/`timestamp`/`sign`/`token` 不可被覆盖。

## 2.2.5 可信设备校验（业务码 506）与两种托管模式

过了版本门槛后，`setVoip` 仍可能返回 `506 未授信设备,开启失败!`。这不是版本问题：原 App 在
调用业务开关之前会先向服务端查询“本机是否已授信”，即 `CallLogic.querySafeDevice`，请求体恰好三个
字段：

```json
{ "sso_token": "<真实 MobileAuth token；失败后备查询为空字符串>", "equipment_type": "1", "device_id": "<设备标识>" }
```

对应的服务端路径（APK 内端点目录 `JegoTripApi.<clinit>`）是
`service/voip/v1/verificationTrustfulDevice`；调用方读回 `body.code` 与 `body.authentication_code`。

SimAdmin 的实现方式：

- 部署配置新增**可选**端点（三者都缺省时行为与以前完全一致）：
  ```jsonc
  "endpoints": {
    "device_enroll": "api/device/sec/v1/enroll", // 匿名调用，body 只有 {"deviceId":…}
    "security_verify": "api/service/voip/v1/securityVerify", // body 只有 {"deviceId":…}
    "verification_trustful_device": "api/service/voip/v1/verificationTrustfulDevice"
  }
  ```
- 流程在登录前先按配置 enroll，取得的 enrollId 仅供当次登录；随后在 `csb/token` 之后、业务开关之前执行已有设备查询，
  把服务端回答写成有界日志：
  `app_login_device_trust step=enroll|security_verify authentication_code=<…>`、
  `app_login_trust_decision authentication_code=<…>`；
- 这些返回值**只是报告**，不是授权凭据：程序不会把它们当成“已授信”去跳过任何校验，
  业务是否真正开启仍由 `setVoip` + 读回确认决定；
- `setVoip` 返回 `506` 时，任务以专用错误码 `app_login_device_untrusted` 结束（前端有对应中文提示），
  不会退化成“通用拒绝”或伪造成功。

**边界与原字节校准**：`querySafeDevice` 的 `sso_token` 来自 MobileAuth 的 receiveToken 第二个参数，
不是 App 登录会话；原 receiveFail 后备分支传空字符串，`equipment_type` 为字符串 `"1"`，
调用普通 `HttpRequest.request`，正文不加密。SimAdmin 没有真实 MobileAuth token 时，只复现此已有设备
后备查询，仍用 App 会话在 query 做 HTTPS 身份认证；不会把会话 token 填成运营商 token。
`enroll` / `securityVerify` / `setVoip` 仍保持原加密请求，TLS 校验不变。

授信**两端都有状态，但服务器是授权依据**：原 App 在服务器外层 code0 / authentication_code1 后，
把区号+号码的 MD5 放到本地 `phone_safe_num`；收到 setVoip506 会删除该缓存。稳定 UUID 位于
`setting_power / phone_uuid` 和 `device.dat`，并随设备报告/业务请求发给服务器。本地标记可减少页面提示，
不创造授信或服务权益。UUID、enrollId、HTTP200 或账号注册年份均不能替代合法号码认证。
服务器内部表、授信有效期、撤销策略和不同账号的规则尚未知，不能猜成永久有效或普遍强制验证。

此前真实服务已拒绝本账号/该设备组合（setVoip506）；查询校准不代表授信已通过。原始证据和最新只读审查见
`.local/jegotrip/hosting-prereqs-apk2-20261103/{flows,trust-storage,trust-cache-callers}.txt` 与
`.local/jegotrip/trust-push-audit-20261104/TRUST_STORAGE.md`。

### 2.2.6 已实测的授信结论（2026-11-03，410 + 真实服务）

当前客户端已实际尝试的链路是（不等同于原 App 所有认证分支均已复刻）：

```
ensure_app_version → device/sec/v1/enroll（匿名 n_token）→ 拿到 enrollId(32位)+expireTime
→ 登录 body 携带 enrollId → csb/token → securityVerify → verificationTrustfulDevice
→ getCallStatus → setVoip
```

日志证据（有界，不含凭据）：

```
app_login_device_trust_shape step=enroll enrollId=str:32 expireTime=str:19
app_login_device_enroll id_len=32
app_login_device_trust_shape step=security_verify authentication_code=num:2
app_login_trust_decision authentication_code=Some(2)
app_login_reject_fields endpoint=api/service/voip/v1/setVoip code=506 msg="未授信设备,开启失败!"
```

即：**`enrollId` 已拿到并已随登录上报，但本设备仍未通过安全设备认证（`authentication_code=2`）**。
APK 里承担这一步的是中国移动一键认证 SDK（`com.cmic.sso.sdk.auth.AuthnHelper`，封装在
`com.cmi.mobile.auth.MobileAuthUtil`），`TrusteeShipVerActivitiy.getToken()` 的
`receiveToken resultCode=` 是相关回调。认证 token、SIM/运营商通道和设备标识是不同材料；
当前证据仅证明本客户端尚未通过授信，不能由字符串扫描推出所有账号/版本都只能用同一种验证方法。
本客户端不会伪造 token，或把 `authentication_code=2` 当成已授信。

因此 SimAdmin 提供**两种托管模式**（`intent`）：

| intent | 行为 | 适用场景 |
| --- | --- | --- |
| `enable_hosting`（默认） | 完整序列，必要时调用 `setVoip` 开启托管；若服务端以 506 拒绝，任务以 `app_login_device_untrusted` 结束 | 设备已授信（或服务端不要求）的环境 |
| `attach_hosting` | **绝不写业务开关**：先读 `getCallStatus`，只有服务端确认 `cs_forward=2`（已开启）才继续建账号并启动接收器；否则以 `app_login_business_not_enabled` 结束 | 已在手机 App 开启托管的账号，本机只接管接收 |

实测（真实服务，账号当前托管未开启）：

```
POST /api/jegotrip/login/attempts  {intent:"attach_hosting"} → 202
phase: queued → checking_business → failed  error=app_login_business_not_enabled
business_state=not_requested   （证明没有任何写业务开关的请求）
```

**结论**：已实现并测试 HTTP 登录、授信查询和接管入口，但尚未通过真实服务的设备授信，
也尚未完成真实账号的完整原生接收验收。手机 App 的合法开通可作为后续接管的前置条件；
不能据此宣称“只差开通、后续必然成功”。开通后仍须逐项验证原生会话、短信、通话/媒体和停止清理。

### 2.2.7 已验收的真机结果（2026-11-03，`4ad682b9`）

| 能力 | 真实服务结果 |
| --- | --- |
| App 登录 + 绑定号码 + 账号记录（`intent=authenticate`） | **通过**：`completed=true`、`masked_number=***7634`、生成本地账号 `f70bc6cd…` |
| 版本门槛（`app-version` 头） | 通过（`524` 消失） |
| 设备注册 `device/sec/v1/enroll` | 通过：返回 `enrollId`(32) + `expireTime`(19)，已随登录上报 |
| 安全设备校验 `securityVerify` / `verificationTrustfulDevice` | 已调用，服务端回答 `authentication_code=2` |
| 开启托管 `setVoip` | 仍 `506 未授信设备`（需服务端认可的合法验证，不能由该次拒绝推出所有账号只支持一种认证） |
| 接管 `intent=attach_hosting` | 正确拒绝：`app_login_business_not_enabled`，`business_state=not_requested`（零写入） |

接管未开启业务的拒绝路径已通过实测；已开启业务的真实接收路径仍待验收，不能视为已经可用。

### 2.2.8 APK 能力 → SimAdmin 对照表（托管相关）

| 能力 | APK 端点 / 组件 | SimAdmin 状态 |
| --- | --- | --- |
| App 登录 | `userCenter/v3/signIn` | ✅ 已实现，真实服务通过 |
| 绑定号码 | `service/user/v1/getUser` | ✅ 已实现 |
| 电话 token | `service/voip/v1/csb/token` | ✅ 已实现 |
| SIP 凭据 | `service/voip/v1/openVoipStatus` | ✅ 已实现（SIP 密码独立 Triple-DES 解密，不与 HTTP 正文 AES/口令 MD5 混用） |
| 托管状态 | `service/voip/v1/getCallStatus` | ✅ 已实现 |
| 开启托管（不自动关闭） | `service/voip/v1/setVoip` | 已实现请求/读回确认；真实服务仍 `506`，关闭业务未实现 |
| 安全设备注册 | `device/sec/v1/enroll` | 已实现（匿名调用，`enrollId` 随登录上报） |
| 安全设备校验 | `service/voip/v1/securityVerify` | 已实现 HTTP 查询，实测返回未授信 |
| 可信设备查询 | `service/voip/v1/verificationTrustfulDevice` | 已实现诊断查询，原 App 认证 token 来源/授信尚未闭合 |
| 一键认证（号码/SIM） | `com.cmic.sso.sdk.auth.AuthnHelper` / `MobileAuthUtil` | 未实现；不能由设备标识替代真实认证材料 |
| 在线状态上报 | `api/service/voip/v1/setJegoMStatus` | ⛔ 未实现（UI 层在线上报，语义未确认） |
| 号码服务开关 | `service/voip/v1/phoneService` | ⛔ 未实现（语义未确认，不是托管开关） |
| App 退出 | `service/user/v1/logout` | ⛔ 未实现（本机不持久化 App 会话） |
| 托管资料 | `service/voip/v1/getProfile` | ⛔ 未实现（当前用安装侧静态运行模板） |
| 原生托管会话（ARC/SARC/Router/TLS） | `libmtc` / SDK 层 | ✅ 已实现（离线端到端测试覆盖） |

### 2.2.9 手机授信迁移与完整托管验收的操作步骤

1. 在本人手机 App 完成服务端认可的合法设备授信；保持 App 数据，取得其 **App `phone_uuid` / `device.dat`**，不是硬件 IMEI 或 SDK 的另一个 UUID。
2. SimAdmin 登录页选“复用手机 App 已授信 UUID”。已有号码先在设备标识管理中做有版本守卫的替换，不能用登录请求静默覆盖旧绑定。
3. 先选 `intent=check_device_trust`（“只查询设备授信”）：登录、核对绑定号码、查询 securityVerify/已有设备后备和业务读回；不 enroll、不取电话凭据、不建原生账号、不改业务、不启动接收。
   此模式允许 HTTP-only 安装上下文，但不是将正常主入口退回“仅认证”。端点未配/查询失败/未知状态都分别显示，结果记录只是指定时间和标识版本的历史观察。
4. 合法条件具备且**原生模板完整**后，明确选择 `attach_hosting` 接管已开启业务，或 `enable_hosting` 请求正常开启。
   服务器仍可要求额外验证或拒绝；只复制 UUID 的真实迁移成功与否必须实测，不从静态分析保证。
5. 本人号码真实外来短信、来电和双向媒体分别验收；短信列表应有对应入库、原 ACK 与接收时间证据。
6. `stop` 后确认原生注销 → SDK logoutSession → 全部 Join → stopped，且没有自动关闭服务端业务。

`device_trust` 观察只包含本地设备行 id/版本、时间、有限认证码/错误码和业务读回；不包含 UUID、账号、密码或 token。
查询本身仍会正常登录服务，必须明确授权；页面保存 UUID 和配置不会自动触发查询或服务操作。
完整说明见 [最小配置与授信材料](JEGOTRIP_MINIMUM_CONFIGURATION.md)。

## 2.3 设备标识：默认随机、持久复用、手工指定

这是**客户端标识管理**，不是绕过认证。一个标识不借给不同号码是本项目的隔离策略；朋友描述的
服务端全局限制仍须实测，不能把此策略当作已证明的全部服务端规则。

- **默认 `store`**：新安装不必填写 `http.device_id`。首次明确提交登录前生成大写 UUID v4 并落库；
  同一登录身份在重试、密码更改和重启后复用。旧配置已有固定值时，仅首次保留原值，避免擅自旋转；
  其他新账号仍独立生成，不共用旧值。
- **按认证号码绑定**：预登录只记服务域 + 登录身份的哈希；登录成功并取得绑定号码后，才与规范账号 key
  关联。一个号码的手机号/邮箱等别名收敛到同一标识。新别名若发现已有标识，会在任何电话 token、
  授信或业务开关请求之前，以该标识重新认证一次；号码发生不一致则失败，不转移旧所有权。
- **手工指定**：首次登录可选“手工指定自己的标识”，填写 8–64 位字母、数字、`_`、`-`。
  已有标识更换必须用下方“设备标识管理”的版本守卫操作，不能用普通登录请求默默覆盖。
- **配置兼容**：`http.device_identity_mode` 可为 `store`（默认）或 `static`。后者要求显式 `device_id`，
  仍遵守同样的唯一性/号码隔离；不能把一个固定值交给多个号码使用。
- **分层**：这里只管理 App HTTPS 的 `deviceId` / `device_id`。SDK 的显式设备参数、物理 IMEI、SIM、
  IMS/NV 均不修改，不能假定它们与这个 UUID 相同。

### 2.3.1 专用表和保护规则

| 表 | 内容 |
| --- | --- |
| `jegotrip_device_identities` | 本地行 id、当前标识、生成来源、规范账号哈希、版本、弃用标记及时间 |
| `jegotrip_device_aliases` | 登录域/登录别名的哈希 → 设备标识行（不保存明文账号、密码） |
| `jegotrip_device_identity_history` | 旧标识的保留所有权，阻止改名/删除后被另一号码复用 |

有效行≤64、别名≤256、历史值≤512；达到上限明确拒绝，不覆盖旧记录。列表及字段复制均有界，
坏的持久化行会返回存储错误而非隐藏/反射秘密。设备值仅在鉴权后的页面/API 显示，Debug/错误不回显。

同一事务完成标识预留和登录任务入库；繁忙/无效/存储失败的提交不会留下半份新标识。
登录期间禁止修改标识；接收器的任何旧运行租约/未清理收件 fence 都会阻止旋转和弃用，
不只检查最新 `voice_line_id`。改写使用 `expected_revision`；省略 `account_id` 不清空原号码绑定。
删除是弃用记录，旧值不释放给别人，也不擅自停止接收器或关闭远端业务。

### 2.3.2 鉴权 API / 中文 UI

```text
GET    /api/jegotrip/device-identities
PUT    /api/jegotrip/device-identities
DELETE /api/jegotrip/device-identities/{本地行id}?expected_revision=<版本>
```

PUT 示例（全新标识）：

```jsonc
{"id":null,"expected_revision":0,"account_id":null,"device_id":null} // 后端随机生成
{"id":null,"expected_revision":0,"account_id":null,"device_id":"OWN-DEVICE-0001"} // 指定自己的值
```

修改已有行时提供页面返回的 `id` 和 `revision`，可选绑定已有账号 id；重复/跨号码占用、过期版本、
使用中的修改分别返回明确冲突，绝不自动重试生成。返回只含标识、来源、脱敏号码及使用/版本元数据，
不含账号 key、别名 key、密码、App/SIP token 或 SDK 配置。URL 使用本地行 id，不放真实设备值。

日常启动接收沿用已有线路。新建 WLAN 线路不提供设备标识选择、原始备份或单独的安装配置页。
服务参数缺失时才提供管理员配置入口。旧设备管理界面仅用于隔离测试。
账号已绑定时自动复用已有记录，页面关闭清空输入，不写浏览器存储。
正常认证只接收远端已经开通托管的号码，按服务要求登记设备，不写托管和呼转开关。
重新认证前先停止原接收器。服务端按真实绑定号码、原线路 ID 和版本核对，禁止跨账号或跨版本覆盖。
托管注册被拒、连接超时或会话撤销时，先看线路概览里的具体诊断，避免反复输入密码。

新增回归覆盖 SQLite 重开/并发、别名归并、换号拒绝、CAS/旧值保留、旧接收器 fence、坏行有界拒绝、
真实鉴权管理路由和全部 App 设备字段一致性。两个工作流另外执行仅模拟 API 的桌面/手机 UI 测试；
截图和报告保存在官方 `jegotrip-device-ui-*` 制品。它们与 410 的真实业务验收分开记录。
相关本地收据/失败证据：`.local/jegotrip/device-identity-20261103/` 与 `verified-native-*.json`。

## 2.4 短信 / 来电推送：在线接收、离线唤醒与本地通知

它们不是同一个“推送开关”：

| 层 | 当前能力与边界 |
| --- | --- |
| 服务器在线原生收件 | Router/Common/ARC 长连接的 direct 与 swapCalls 批次，精确短信/来电 receiver 和 scope；已实现软件子集，真实服务器收件尚待验收 |
| Android 厂商离线唤醒 | 原 App 用 JCNewPush.updateToken / MtcEngine.updatePushInfo 注册真实平台 token；Linux 版尚未实现，不会伪造 token 或在进程停止后自动被唤醒 |
| 本地短信显示与通知 | 落库及 SSE/UI 事件已接线；启用规则/目标、静默时段、频率限制、目标指纹、有限重试会影响后续外部通知送达 |
| 本地来电显示/操作 | 来电历史/SSE、原 Inform/Accept/Release 和支持的双向媒体已实现。启用通话媒体后可设置来电通知，实际分机接听和通知送达仍待实测 |

410 在 `96a3a183` 的现场检查中已有 1 个关联原生账号。`native_receivers`、`client_ex` 和
`offline_reception` 已配置，真实接收仍待验证。`native_call_control` 尚未启用，`call_media` 缺失，
还需要确认音频接听端及媒体信任配置。旧版 `5f7a0e9` 的零账号快照仅供历史对照。

### 2.4.1 只读推送诊断

```text
GET /api/jegotrip/push/status
```

鉴权、`Cache-Control: no-store`，读取安装模板字段是否存在、当前原生账号及逐能力ready、
历史无忧行短信/来电和保留收件/待处理短信通知数量；不输出密码、token、receiver id/domain或SDK参数。
诊断不进行 provider 登录/enroll/业务操作，不启动账号或生成接收证明。

- 模板 `*_present` 仅是**配置存在**，不是经服务器验证的 receiver namespace；
- 当前 `incoming_message_ready` / `incoming_call_ready` 仅是**原运行的收件器已武装**，还须真实短信/来电测试；
- `stored_observations` 是**历史落库数量**，不从旧记录恢复当前ready；未初始化的表返回null，而非冒充已验0；
- 外部收件与namespace验证保持 `requires_external_sms_call_test` / `requires_original_binding_evidence`，
  不因有历史记录/Socket在线/SDK登录就变成已验证；
- 匹配 bootstrap 中的 AccountAlive 分类现已保留到该原运行的 `account_alive_state`：absent、disabled、unsupported。
  无匹配观察则无此字段；它不表示registerAlive已经发出/成功，活跃引用的协议和必要性仍未闭合。

登录页新增“短信 / 来电推送诊断”和只读刷新，明确显示缺配置/无原生账号/无已武装接收器、
离线唤醒和来电通知未实现，不把App认证摘要显示为推送成功。
新回归覆盖正确普通JSON授信后备、查询仍需合法App会话、历史不能恢复ready、只读HTTP鉴权/无副作用、
Common/TLS matched Alive分类可见且不创造注册结果；原软件与真实设备证据仍分开记录。

### 2.4.2 完整验收不能省略的步骤

1. 真实业务状态和合法设备/号码认证（不借用他人标识、不伪造token）。
2. 正确原生模板、真实匹配bootstrap/login及gateway注册回复。
3. 本人号码的外来短信：原receiver/正文/发送者 → 持久化 → 原回执；UI/SSE及配置的通知通道分别核验。
4. 本人号码的来电：invitation → 原Inform/振铃 → 明确授权answer → Accept及真实双向媒体；第三方来电通知另查接线。
5. 断连/显式重启/配置的重连策略，最后status3注销、SDK logout、全部原IO Join清理。

当前没有上述真实收件/通话证据，不能据隔离peer回归判定本设备推送正常。
审查收据：`.local/jegotrip/trust-push-audit-20261104/PUSH_AUDIT.md`、`push-review-rust-20261104/report.md`，
设备快照：`.local/jegotrip/deploy-410-5f7a0e9/push-state-readonly.json`。

## 2. 受支持的配置形状（不含真实值）

存储的账号配置里，原生路由需要**同时**给出：

```jsonc
{
  "credentials": {
    "sdk": {
      // bootstrap 阶段使用的原始逻辑入口（不是最终目的地）
      "server_address": "<BootstrapEntry>:sarc -h <logical-host> -p <port>;",
      "root_der_base64": "<仅占位，native 不使用>",
      "client_config_decode_key": "<Client 属性解码上下文>",
      "reference_decode_key": "<Common 引用解码上下文>"
    }
  },
  "profile": {
    "route": {
      "router_common": {
        "reference": "Router:tls -h <router-host> -p <router-port> -ri <router-id>;",
        "anchors": [ { "router_id": <id>, "host": "<router-host>", "port": <port>,
                       "authority": "<router-host>", "root_der_base64": "<router root>",
                       "enable_sni": true, "tls_server_name": "<confirmed-service-dns-name>" } ],
        "server_hello": true,
        "access": [],
        "endpoint_index": 0, "resolved_host_index": 0,
        "startup_timeout_ms": 5000, "attempt_timeout_ms": 8000, "compress_above": null
      }
    },
    "authority": "", "enable_sni": false,
    "domain_name": null, "domain_id": null, "application_id": null, "device_info_cc": null,
    // 空字符串 = 由匹配的 loginSession 身份派生 current_user_uri
    "gateway_uri": "",
    // 省略 id 时 Hosting 自动使用原默认对象 #SipGateway
    "gateway_metadata": [],
    "bootstrap_via_router": { "routing": [], "handoff_timeout_ms": 10000 }
  }
}
```

规则（实现即断言）：

- 上例适用于证书服务名独立、服务端先发问候的 Router。`authority` 与 `host` 保持一致。只为有独立可信来源的服务名设置 `tls_server_name`，并开启该端点的 SNI。`server_hello` 需要所有端点的 `-ri` 为正数，其他部署按实际协议选择，默认关闭。
- 安装模板用于新建接收器。已有接收器持有独立的配置与版本，更新模板后需分开核对。不要重复创建线路来更新连接参数。
- bootstrap 模式下**目的地未知**：`server_address` 只是 bootstrap 入口，最终逻辑入口与
  `DomainName/DomainId/AppId/CC` 只能来自匹配的 `getAppConfigs` 回复；预填这些字段、
  预填 `id`、非零 endpoint/resolved 偏移都会被拒绝。
- 空 `gateway_uri` **仅**在该路由合法；其他路由必须显式给出 URI。
- 显式给出的托管对象 `id` 会被保留；未给出才注入 `#SipGateway`。
- Handoff 预算 ≤120 秒，且实际 deadline = min(attempt 预算, handoff)。
- 未获匹配回复前不建立目的地 TCP；bootstrap actor 先 Join 释放。

## 3. 运行步骤（本机/设备一致）

### 日常接收和自动化

- 新建线路可选用[独立手机核对工具和使用说明](../backend/src/connectivity/app_voice/providers/jegotrip/tools/README.md)。单台 ADB 设备自动选择，多台使用 `-s SERIAL`。不要求 410 在线。它只核对卡槽和可读取的连接、音频设置，不迁移登录会话或代替账号认证。
- 开机接收只使用已绑定的本地配置建立新连接，不读取浏览器或手机的登录会话。手机插卡前点「暂停接收」，插卡后如果业务已关闭，请先在官方 App 确认恢复，再点「恢复自动接收」。没有可靠证据时不从网络位置推断业务状态。
- 「概览」设置断线重连。自动接收模式下，支持短信的线路默认补收离线短信、断线自动清理，用户不能关闭。账号列表仍是摘要，登录管理端后选中线路，在「基本信息」查看完整绑定号码及已保存的登录名。
- 「自动化 → 收到短信后转发」与「通知 → 转发规则」使用同一份配置。不要同时建立两条相同的转发规则。无忧行没有自己的基带，定时维护需另选一条物理线路。收件事件不能直接重启设备、基带、拨号或发短信。
- 预设脚本只从设备管理员安装的 `/etc/systemd/system/simadmin-task-<任务名>.service` 中选择。任务名以小写字母起始，仅允许小写字母、数字、短横线和下划线，最多 48 个字符。文件与目录须由 root 持有，不允许软链接或组/其他用户写入。服务须为 `Type=oneshot`、`RemainAfterExit=no`。建议使用独立低权限用户并设置 `TimeoutStartSec=45s`，安装后由管理员执行 `systemctl daemon-reload`。
- 收信触发只列出任务名以 `sms-` 开头的预设，例如 `simadmin-task-sms-indicator.service`。每个任务名每分钟最多触发一次，忙时不排队。只监听运行中本线路新提交的短信事件，不回放历史，不把短信正文、号码、配置或用户输入传给进程。定时和手动执行也不接受网页上传命令。

### 转到 Linphone 分机（只接听）

1. 在 Linphone 注册自己的 PBX 分机。410 是通往 PBX 的另一条线路，不用无忧行账号登录 Linphone。先在 PBX 上确认该分机在线、允许从对应 Trunk 路由到该分机。
2. 在无忧行「概览」暂停接收，等原任务释放，再进入「IMS 与 Trunk → 配置 Trunk」。选择和 PBX 匹配的静态 Peer 或主动 REGISTER，填写 PBX 地址、SIP 端口及本线路独占的本地 SIP 端口。选「绑定待接」，「呼入绑定」填 Linphone 分机号。仅接听无需开启外呼。媒体参数还没准备好时，关闭启用开关即可先保存草稿。
3. 「选择媒体配置」需要受信任的 `call_media` 对象，而非整份账号配置或手机报告。导入前核对媒体服务身份、根证书、路由和 410 可达 PBX 的本地音频地址；不要用管理页地址或 Router 证书猜填。此入口不接收另一个 Trunk、外呼开关或来电通知授权。只在可信网络上传送明文 RTP；双方必须有共同的编解码格式，410 不做转码。
4. 导入完成后启用 Trunk 并保存，回概览恢复自动接收。依次检查托管已注册、来电就绪、分机路径已监听或已注册。以上状态齐全才安排用户拨入；观察分机先响铃、接听后才接通，检查两端都能听见、挂断后线路回到空闲。多条线路分别验证，不要复用本地 SIP 端口。

### 接口和验收步骤

1. 已有账号从「SIM 卡 → 对应无忧行线路 → 概览」启动。新号码在「新建 WLAN 线路」选择无忧行，确认官方服务中已开通托管后完成认证。共享配置供新线路使用，已有线路保留自己的配置。
2. `POST .../resume` 记住自动接收，`POST .../stop` 暂停并清理。旧 `POST .../start` 仍可单次启动，不为旧导入自动开通开机接收。提交成功返回 `sdk_login_pending`。
3. 轮询账号视图直到 `phase == "hosted"`；此时按能力分别观察：
   - `incoming_message_ready`（原生 `native_receivers` 或旧式 `incoming.receiver_kind == "Sip.Request"`）
   - `incoming_call_ready`（需要通话配置）
   - `provider_availability` 仅在对应能力就绪时变为 `available`
4. 外部 RTP 接听时，在响铃的原线路点「接听来电」，在外部音频端配置本机音频端口，填入该音频端生成的应答 SDP。核对明文 RTP 目标地址后点「确认接听」。浏览器只控制通话，分机线路在分机接听。拒接只处理仍在响铃且尚未排队接听的来电。响应丢失时先回读当前通话，避免重复提交。
5. 收件：`GET .../messages`、`GET .../inbox`。短信只有在原始正文、`Sip.Message.From`、
   可选 `Sip.Message.Time` 全部符合受支持文本子集时才分类为 `smgw_text`；其他保持
   `unclassified` 且不写短信表。原 DIRECT/batch 票据在本地提交**之后**才 ACK。
6. `stop`：先 `updateStatus(SipFlag=3)` 注销，再 `logoutSession`，全部 Join 完成才标记
   `stopped` 并释放运行记录。未 ACK 的注销请求可能被原始批次重传，属正常行为。

排障时先记录线路概览的错误文字及 `startup_failure`、`last_error` 和 `phase`，再停止接收。旧版本重启会丢失进程中的错误记录。`ca2acf60` 起，接收启动失败在服务日志中记录限定的阶段和错误类型，不记录号码、服务端地址、证书或认证材料。

410 当前线路启用了服务端先发问候。单次 Router 启动限时 5 秒，获取初始配置和账号连接合计受 8 秒总时限约束。`261b94aa` 的这次失败已收到分配回执，无需据此延长时限或更换登录密码。后续版本区分 RPC 服务错误、明确拒绝、回执附带错误说明和无效地址。除已校验的单次节点提示外，均阻止建立连接及自动重试，不将服务端返回的文字当成新端点或授信依据。

## 4. 明确未完成 / 需单独授权的部分

- **410 设备部署**：使用用户授权的既有安全通道，核对 pinned host key、机器身份、架构及同 SHA 官方制品；
  实际安装提交/运行哈希以 `.local/jegotrip/deploy-410-*/` 的守卫与复验收据为准，部署成功不等于业务可用。
- **真实账号与托管验收**：App 登录/绑定号码已有实测；服务端授信/业务开启、原生接收短信/通话/媒体及
  停止清理仍须分别验证。手机号认证材料不能由 UUID、enrollId、HTTP 200 或本地布尔值代替。
- **真实服务语义未闭合项**：服务端是否强制要求 `registerAlive.AccountAlive.Account`
  （当前只做分类，不乐观注册）、`Mtc_UeSetStatus` 的状态取值、以及任何服务端并发/设备
  绑定规则。没有实测证据前不实现猜测行为。
- **不支持**：SRTP/ICE/P2P、浏览器 WebRTC、发送短信、Locator 完整解析、
  NetStream 全部可靠性语义、跨运行 exactly-once。

## 5. 失败保留原则

所有门禁失败都保留原始失败 ZIP/日志（`.local/jegotrip/*-failure-evidence.json`），只修复
根因，不删除测试、不放宽断言。历史失败示例：预先提供 bootstrap 目的地被静默忽略（改为
admission 错误）、测试 Reader 少读一个字段、`Sip.MessageGw.Oid` 被错误字符集过滤、批次
重传导致“单请求”断言过严、跨 `break` 借用报文（E0597）。
