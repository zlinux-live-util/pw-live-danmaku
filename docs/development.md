# 开发与构建

面向贡献者与打包者：统一架构、Rust/C++ 边界、构建方式、目录结构、依赖许可与测试。

用户侧文档：[config.md](config.md)（KDL 配置与环境变量）、[official.md](official.md)（开放平台）、
[history.md](history.md)、[cookies.md](cookies.md)、[ws-protocol.md](ws-protocol.md)。
协议实测与历史踩坑见 [internals.md](internals.md)。

## 架构

单个 Rust 可执行文件，主界面是终端 TUI；PipeWire 叠加层是可选的第二输出。没有 IPC、没有
`pw-live-danmaku-cli` 子项目、没有 systemd 单元。

| 模块 | 职责 |
| --- | --- |
| `config.rs` | `clap` 命令行、KDL 配置（`kdl` crate）、`PW_LIVE_DANMAKU_*` 环境变量，按 默认值 < 文件 < 环境 < 命令行 合并 |
| `model.rs` | 平台无关的 `Message` / `Fragment` 模型；入场与礼物合并器（`EntryMerger` / `GiftMerger`） |
| `event.rs` | 源到核心的事件：`Message`、`Stats`、`Connected`、`Disconnected`、`Status` |
| `web.rs` | 直播间网页源：buvid3、WBI 签名、`room_init`、`getDanmuInfo`、TLS WebSocket、压缩包解压、JSON/无 schema protobuf 事件解析、心跳与自动重连 |
| `official.rs` | 直播开放平台源：HMAC-SHA256 签名、`/v2/app/start`、WS 鉴权、双心跳、`/v2/app/end`、`LIVE_OPEN_PLATFORM_*` 映射、自动重连 |
| `pb.rs` | 无 schema 的 protobuf 读取器（`data.pb` 等 base64 blob） |
| `stats.rs` | 观众数据：解析房间页内嵌的 Neptune JSON、`get_info` 在线数兜底、解析 `WATCHED_CHANGE` / `ONLINE_RANK_COUNT` / `ONLINE_RANK_V3` 等 WS 命令，以及 20 秒轮询线程 |
| `state.rs` | `SharedState`（最近消息、`RoomStats`、连接状态）与 `Shared = Arc<Mutex<SharedState>>` |
| `core.rs` | 源事件分发、发布行（写入 `Shared`、TUI 通道、`--ws` 广播、历史）、合并器定时 flush、秒数计时 |
| `wire.rs` | `--ws` 的 v1 制表符帧编码（含转义/RTF 标签）与 TUI 使用的 `Line` 投影；单测覆盖编码与投影 |
| `ws_feed.rs` | 回环 `127.0.0.1` 上的 tokio-tungstenite WebSocket 服务端 |
| `history.rs` | 历史 JSON 的读取、节流原子写与恢复 |
| `protocol_line.rs` + `render_tui.rs` | TUI 的 `Line` 类型与 RTF 样式解析（`render_tui.rs`），以及宽度折行和行渲染 |
| `images_tui.rs` | TUI 头像后台下载线程与 ratatui-image 协议选择 |
| `tui.rs` | ratatui 终端界面：顶栏状态、右上角观众数据、滚动回看、按键与图片开关 |
| `overlay.rs` | CPUI 离屏渲染器：透明目标、聊天行、置顶醒目留言卡片、头像图片缓存、BGRA 快照拷贝 |
| `pipewire.rs` | 通过 C ABI 调用 `cpp/pw_bridge.cpp`，启动 PipeWire 节点线程与退出清理 |
| `http_util.rs` | 共享的 ureq agent（显式 NativeTls）与 User-Agent |
| `main.rs` | 解析配置、组装 tokio runtime 与各任务、`--dump`/TUI/overlay 运行模式、信号处理 |
| `cpp/pw_bridge.cpp` | 唯一的 C++：把 `pw-video-simple-interface` 的 `VideoNode` 包成 C ABI，转发帧与状态回调 |
| `lib/pw-video-simple-interface/` | git 子模块：PipeWire 节点注册、缓冲声明、帧率协商、帧回调契约 |

`Message` 是链路分界线：`web.rs` 与 `official.rs` 把各自事件翻译为 `Message`，渲染、历史、`--ws`
只认识 `Message`。官方源没有关注/分享事件；它和网页源都可用 TUI、叠加层、历史和 `--ws`。

### 任务与线程

- **tokio runtime**（2 个工作线程）：源会话（网页 WS 或官方 start/WS/heartbeat/end）、核心事件分发、
  `--ws` 服务端、信号监听（SIGINT/SIGTERM/SIGHUP 置 `stop`）。
- **核心分发任务**：把源事件写入 `Shared`，并通过 `std::sync::mpsc` 发一份 `Message` 给 TUI；同时向
  tokio `broadcast` 通道发 `--ws` 行。入场/礼物的合并与定时 flush 也在这里。
- **统计轮询 OS 线程**：每 20 秒按已知的真实房间号抓房间页 / `get_info`，更新 `SharedState.stats`。
- **TUI 线程**（主线程）：ratatui 事件循环，轮询 `Shared` 的状态与统计数据并消费消息通道。
- **PipeWire 线程**（仅 `--overlay`）：`pwvideo::VideoNode::run()` 循环；每帧回调从 `Shared` 拷贝最近
  160 条消息快照，在 `OverlayRenderer` 内渲染到 BGRA 帧并交给节点。帧回调不做网络访问；
  头像由 `OverlayRenderer` 的后台下载线程预先取回并缓存。
- **信号/退出**：`stop` 置位后源任务会尽快结束当前会话；官方源在返回前调用 `/v2/app/end`，主线程
  等待 runtime 收尾、停止 PipeWire 节点并写入历史。

### 为什么渲染用 CPUI 的 Offscreen

叠加层需要的是「渲染到一块透明 BGRA 离屏缓冲」，不需要窗口、输入、GPU 上下文或事件循环。
CPUI 的 `Offscreen` + `Context::frame` 可以在无显示服务下运行，快照本身就是预乘 alpha 的
`0xAARRGGBB`（小端字节序为 BGRA），可直接拷给 PipeWire；同时复用 CPUI 的字体、折行、
富文本颜色和布局。当前差距是 CPUI 没有文字描边 API，叠加层暂时不画黑色描边。分支里 CPUI
通过本地路径 `../cpui/crates/cpui` 引入，正式采用前需要改成可分发依赖。

### Rust/C++ 边界

只保留 PipeWire 节点所需的 `cpp/pw_bridge.cpp` 与固定版本的 `pw-video-simple-interface`。桥接层
不包含渲染、协议或状态，只提供 `pw_bridge_create/start/run/quit/stop/streaming/error/destroy` 与
帧/状态 C 回调。`build.rs` 用 `pkg-config` 探测 `libpipewire-0.3`，再用 `cc` 以 C++20 编译桥接层与
子模块源码。

## 构建

```bash
git submodule update --init --recursive   # lib/pw-video-simple-interface
cargo build --release                     # target/release/pw-live-danmaku
cargo test                                # 单元测试
cargo install --path . --locked           # 安装到 ~/.cargo/bin/pw-live-danmaku
cargo clippy --all-targets                # 可选
```

需要 Rust（edition 2024，`rust-version = "1.95"`）、C++20 编译器、`pkg-config`、`libpipewire-0.3` 开发文件、
fontconfig 与 OpenSSL（`native-tls`）。没有 Makefile、没有 systemd 安装目标；需要重连、
历史、配置都通过程序自身处理。

## 测试

```bash
cargo test
```

单元测试内嵌在对应模块的 `#[cfg(test)] mod tests` 中（当前 39 个，另有 1 个忽略的离屏渲染基准）：
历史文件往返、容量保留最新行、房间隔离与 4 MB 落盘裁剪、UTC 时间格式，v1 帧编码与 RTF/`noparse`/alpha 处理，官方 API 签名向量、
鉴权回包解析（明文/压缩）、IPv6 WSS URL，WBI mixin 向量，web 守卫等级、帧解析与嵌套压缩解包，
房间页统计解析，protobuf 长度溢出防护，配置范围与合并窗口钳制，TUI 渲染/折行/金额与时长格式化/
头像颜色与滚动边界，以及 overlay 的置顶 SC 过期与协商尺寸重排。端到端检查：

```bash
cargo run -- --demo --dump /tmp/demo.png
cargo run -- --room 545068 --seconds 20 -v
```

`--dump` 不需要 PipeWire；`--overlay` 需要可用的 PipeWire 会话。

## 目录结构

| 路径 | 内容 |
| --- | --- |
| `Cargo.toml`, `Cargo.lock` | Rust 包与锁定依赖 |
| `build.rs` | 编译 `cpp/pw_bridge.cpp` 与 `lib/pw-video-simple-interface/src/pwvideo.cpp`，链接 PipeWire |
| `cpp/pw_bridge.cpp` | PipeWire 节点的 C ABI 薄桥接 |
| `src/*.rs` | 统一 Rust 实现（见上方模块表） |
| `lib/pw-video-simple-interface/` | git 子模块：PipeWire 视频节点库 |
| `docs/` | 用户与开发文档、示例图 |
| `README.md`, `README.zh-CN.md` | 英文/中文 README |

## 依赖与许可

Rust crate 由 Cargo 管理；系统库动态链接：

| 库 | 用途 | 许可 |
| --- | --- | --- |
| fontconfig | 字体查找与注册 | MIT 类 |
| PipeWire | 视频节点 | MIT OR LGPL-2.1+ |
| OpenSSL | TLS（native-tls、tungstenite、ureq 共用） | Apache-2.0 |
| `pw-video-simple-interface` | PipeWire 节点封装（子模块，源码编入） | MIT |

Rust 依赖的主要 crate：tokio、tokio-tungstenite、ureq、ratatui、ratatui-image、cpui、
kdl、serde/serde_json、image、clap、brotli、flate2、hmac/sha2/md-5、base64。
各 crate 的许可随 `Cargo.lock` 与 cargo 元数据可查。OBS 侧
[obs-pwvideo](https://github.com/tasokait/obs-pwvideo) 是独立 GPLv2 程序，只通过 PipeWire 节点数据流
交互。原实现中的协议结论与实测记录保留在 [internals.md](internals.md)。

## 贡献

- 行为改动附命令与输出；协议结论附抓包或复现命令。
- 修改渲染前先读 [internals.md](internals.md) 中与协议和排版相关的实测约束。
- 本项目无 CLA，贡献按 MIT 进入本项目。
