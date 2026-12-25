# pw-live-danmaku

**以终端 TUI 为主的 B 站直播弹幕查看器，可选输出透明 PipeWire 视频节点给 OBS。**

[English](README.md) · [简体中文](README.zh-CN.md)

程序是单个 Rust 可执行文件。终端界面（`--tui`，默认）是主要入口；`--overlay` 可以把同一份弹幕
额外发布为透明视频节点，也可以只给 `--overlay` 而不开 TUI。C++ 只剩下连接
[`pw-video-simple-interface`](https://github.com/zlinux-live-util/pw-video-simple-interface) 的
薄桥接层。没有浏览器、没有子进程、没有 IPC 守护进程，也不需要 systemd 单元。

## 特性

- **TUI 优先**：滚动回看、按身份着色、表情/RTF 解析，以及 Kitty / Sixel / iTerm2 / 半块终端的
  头像图片和首字母回退（`--no-images` 关闭图片请求）
- **TUI 右上角数据**：B 站人气值（`人气`，即公开的 `online` 字段，不是同时在线人数）、房间观众榜计数、
  累计看过、当前榜一 (`榜一 名字 (分数)`)。数值由直播间 WebSocket 事件与定时抓取的房间页合并而来，
  两个源都能显示；PipeWire 叠加层只画弹幕，不带这块统计
- **可选 PipeWire 叠加层**：用 cairo/pango 离屏渲染的透明 BGRA 视频节点，显示同样的弹幕行
- **两个 B 站源**：直播间 WebSocket（`--source web`，cookie 可选）或直播开放平台官方 API
  （`--source official`，AccessKey + 项目 ID + 主播身份码）
- **自动重连**：两个源都在断线后按指数退避重连（1 秒起，最长 30 秒）；官方源每场结束或重连前都会
  调用 `/v2/app/end` 收尾
- **消息合并**：入场提示与同一观众的连续同种礼物合并为一行（窗口可配）
- **跨重启历史**：`--history N` 把最近 N 行保存为 JSON，下次启动恢复进窗口；醒目留言不保存
- **本机 WebSocket 源**：`--ws [PORT]` 在回环地址上用带类型的制表符分隔文本帧推送每一行；
  `--ws-rtf` 加上 Resonite 富文本标签。格式见 [docs/ws-protocol.md](docs/ws-protocol.md)
- **KDL 配置文件**，优先级：`默认值 < 配置文件 < PW_LIVE_DANMAKU_* 环境变量 < 命令行参数`
- **离线工具**：`--demo` 生成固定示例弹幕；`--dump FILE` 不依赖 PipeWire 渲染一帧 PNG；
  `--count N` / `--seconds N` 限定运行时间或行数

## 安装

### 从源码

```bash
# Arch 依赖
sudo pacman -S --needed base-devel rust cargo pkgconf cairo pango libpipewire openssl

git submodule update --init --recursive   # pw-video-simple-interface（PipeWire 节点）
cargo build --release                     # -> target/release/pw-live-danmaku
cargo install --path . --locked           # -> ~/.cargo/bin/pw-live-danmaku
```

Rust 侧用 `cairo-rs` / `pango` / `pangocairo` 把叠加层直接离屏渲染进 BGRA 缓冲：复用系统库，
不引入完整 Rust GUI 框架（egui、iced、slint）所需的 GPU / 窗口系统依赖；理由见
[docs/development.md](docs/development.md)。`build.rs` 只编译 `cpp/pw_bridge.cpp` 与
`lib/pw-video-simple-interface` 子模块。

## 使用

```bash
pw-live-danmaku                              # 读取默认配置并打开 TUI
pw-live-danmaku --room 545068                # web 源 + TUI
pw-live-danmaku --overlay                    # 只开 PipeWire 叠加层
pw-live-danmaku --tui --overlay              # TUI 与叠加层同时运行
pw-live-danmaku --room https://live.bilibili.com/545068
```

### 配置文件

默认路径是 `$XDG_CONFIG_HOME/pw-live-danmaku/config.kdl`，否则
`~/.config/pw-live-danmaku/config.kdl`。`--config PATH` 可覆盖；默认文件不存在不报错，显式指定的
文件必须存在。含凭据时请保持 `chmod 600`。

```kdl
room "1746707149"
source "official"              // "web"（默认）或 "official"

official {
    access-key-id "..."
    access-key-secret "..."
    project-id 3548765272538059
    identity-code "..."
}

node "pw-live-danmaku"
size "480x350"
fps 24
font "Zpix"
font-size 28
card-font-size 28
cookie-file "~/.config/pw-live-danmaku/cookie"

history 20
history-file "~/.config/pw-live-danmaku/history.json"

ws 7789
ws-rtf #true

// tui #true                  // 两个运行开关都不写时默认开 TUI
// overlay #true              // 可与 tui 同时开
```

全部节点、环境变量与优先级见 [docs/config.md](docs/config.md)；开放平台生命周期和错误码见
[docs/official.md](docs/official.md)。

### TUI 按键

| 按键 | 作用 |
| --- | --- |
| `q`、`Esc`、`Ctrl-C` | 退出 |
| `↑` / `k`、`↓` / `j` | 上下滚动一行 |
| `PgUp`、`PgDn` | 上下翻页 |
| `Home` / `g`、`End` / `G` | 跳到顶部 / 底部 |
| `c` | 清屏 |
| `i` | 开关图片 |

顶栏显示连接状态、消息数和来源/房间，右上角显示观众数据；底栏显示来源、状态与按键提示。

### OBS 叠加层

OBS 自带的 `linux-pipewire` 不能选择任意 PipeWire 节点，请使用
[obs-pwvideo](https://github.com/tasokait/obs-pwvideo)：

1. 运行 `pw-live-danmaku --overlay`（或 `--tui --overlay`）。
2. 在 OBS 添加 **PipeWire Video**，选择 **Live Chat**（描述 `--desc`），节点名用 `--node`（默认
   `pw-live-danmaku`）。
3. 源宽高必须与 `--size` 完全一致；协商出的尺寸更小会裁剪而不是缩放。

### 不接 OBS / 离线验证

```bash
pw-live-danmaku --demo --dump /tmp/panel.png
pw-live-danmaku --room 545068 --dump /tmp/live.png --count 3 -v
pw-live-danmaku --room 545068 --seconds 20 -v
websocat ws://127.0.0.1:7789/           # 配置或参数里打开了 ws 时
```

### Cookie（web 源）

匿名连接会打码昵称。要真实昵称，把浏览器 cookie 存进 `chmod 600` 文件并用 `--cookie-file` 指定
（比 `--cookie` 好，后者在 `ps(1)` 里可见）。详情见 [docs/cookies.md](docs/cookies.md)。

## 参数

| 参数 | 默认值 | 说明 |
| --- | --- | --- |
| `--config PATH` | XDG 配置路径 | KDL 配置文件 |
| `--room ID\|URL` | `web` 源必填 | 房间号或直播间链接（短链接会解析） |
| `--source web\|official` | `web` | 弹幕源 |
| `--cookie STR` / `--cookie-file PATH` | | web cookie（推荐文件；`~` 会展开） |
| `--access-key-id`、`--access-key-secret`、`--project-id`、`--identity-code` | | 开放平台凭据 |
| `--tui`、`--overlay` | 都不写时开 TUI | 独立开关，可同时给 |
| `--no-images` | 关 | 关闭 TUI 图片请求 |
| `--max-messages N` | `300` | TUI 回看行数上限 |
| `--size WxH` | `480x1080` | 叠加层尺寸 |
| `--fps N` | `30` | 叠加层帧率上限 |
| `--node NAME` / `--desc TEXT` | `pw-live-danmaku` / `Live Chat` | PipeWire 节点名与显示描述 |
| `--font NAME`、`--font-size N`、`--card-font-size N`、`--font-file PATH` | | 字体（回退链、像素字号、额外字体文件） |
| `--entry-merge MS` / `--gift-merge MS` | `5000` / `3000` | 合并窗口毫秒，`0` 关闭 |
| `--history N` | `0` | 保存并恢复到窗口的历史行数 |
| `--history-file PATH`、`--history-label TEXT` | | 历史路径与分隔文字 |
| `--ws [PORT]` / `--ws-rtf` | 关 / 关 | 本机 `127.0.0.1` WebSocket 推送（默认端口 `8765`）与富文本模式 |
| `--demo` | | 固定示例弹幕，不联网 |
| `--dump FILE` | | 渲染一帧 PNG 后退出 |
| `--count N`、`--seconds N` | `0` | 推送 N 行或运行 N 秒后停止 |
| `--verbose`, `-v` | | 协议、状态与消息日志 |
| `--version`、`--help` | | 版本 / 参数摘要 |

除 `--no-images`、`--max-messages` 外，每个参数都有对应的 KDL 节点和 `PW_LIVE_DANMAKU_*` 环境变量，
见 [docs/config.md](docs/config.md)。

## 文档

| 文档 | 内容 |
| --- | --- |
| [docs/config.md](docs/config.md) | KDL 配置、环境变量、优先级与错误处理 |
| [docs/official.md](docs/official.md) | B 站直播开放平台：生命周期、事件映射与排错 |
| [docs/ws-protocol.md](docs/ws-protocol.md) | 本机 WebSocket 帧格式（类型、字段、富文本） |
| [docs/history.md](docs/history.md) | 历史文件行为与格式 |
| [docs/cookies.md](docs/cookies.md) | 安全地获取与传递 cookie |
| [docs/development.md](docs/development.md) | 架构、Rust/C++ 边界、构建、测试与目录结构 |
| [docs/internals.md](docs/internals.md) | 原实现的协议实测与踩坑记录 |

## 未实现

- **Twitch**：目前只支持 B 站。
- **自动发现房间号**：需要手动给出房间号。
- **语音弹幕**（`dm_type == 2`）按普通文本绘制。

## 许可

MIT，见 [LICENSE](LICENSE)。系统库动态链接并遵循各自许可，见
[docs/development.md](docs/development.md)。
