# 配置文件与环境变量

从这一版起，设置可以写在 KDL 配置文件里，也可以用环境变量覆盖，最后命令行参数仍然最优先：

```text
默认值  <  配置文件  <  PW_LIVE_DANMAKU_* 环境变量  <  命令行参数
```

配置文件用 [KDL v2](https://kdl.dev/) 编写，解析器是 Rust 的 `kdl` crate（纯 Rust 依赖，不再需要 C 解析器子模块）。

## 路径

- 默认：`$XDG_CONFIG_HOME/pw-live-danmaku/config.kdl`；`XDG_CONFIG_HOME` 未设或不是绝对路径时用
  `~/.config/pw-live-danmaku/config.kdl`。
- 显式指定：`--config PATH` 或 `PW_LIVE_DANMAKU_CONFIG=PATH`。开头的 `~` 会展开为 `$HOME`。
- **默认路径不存在不是错误**：没有配置文件就按默认值 + 环境变量 + 参数运行，和以前一样。
- **显式指定的文件必须存在**；读取失败、KDL 语法错误、未知节点、类型不对都会以非零退出码报错，
  不会悄悄忽略。
- `--help` 优先于配置文件：不会因为配置文件写错了而看不到帮助。

## 完整示例

```kdl
// 节点名与命令行长参数同名（去掉开头的 --）。
room "1746707149"
source "official"                 // "web"（默认）或 "official"

official {
    access-key-id "..."
    access-key-secret "..."
    project-id 3548765272538059
    identity-code "..."
}

node "pw-live-danmaku"
desc "Live Chat"
size "480x350"
fps 24
font "Zpix"
font-size 28
card-font-size 28
font-file "/path/to/font.ttf"     // 可重复
entry-merge 5000
gift-merge 3000

cookie-file "~/.config/pw-live-danmaku/cookie"
// cookie "SESSDATA=..."           // 与 cookie-file 互斥，二选一

history 20
history-label "历史"
history-file "~/.config/pw-live-danmaku/history.json"

ws 7789
ws-rtf #true
tui #true                         // 默认运行模式：两个开关都不写时开 TUI
// overlay #true                  // 额外（或只）开 PipeWire 叠加层，可与 tui 同开
// ws                           // 不带值 = 默认端口 8765；ws #false 关闭
// demo #true
// verbose #true
// seconds 0
// count 0
// dump "/tmp/panel.png"
```

规则：

- 每个标量节点带**一个**值；字符串通常加引号，`source official` 这种 KDL v2 裸标识符也可用。
- 布尔值写 `#true` / `#false`（KDL v2 语法），也接受字符串 `"true"` / `"false"`。
- `ws` 可以不带值（默认 8765）、带端口（`ws 7789` 或 `ws "7789"`），或 `ws #false` 关闭。
- `tui` / `overlay` 各带一个布尔值；两者都为 `#false` 或都不写时按默认开 TUI。`overlay #true` 与
  `tui #true` 同时写表示同时运行。
- `ipc` 节点已移除；旧配置里残留 `ipc` 会在启动时报错，删掉该行即可。
- `font-file` 可写多个节点，值按出现顺序累积。
- 节点不支持 KDL 属性（`key=value`）和未知子节点；`official` 是唯一带子节点的块。
- `official.project-id` 必须是正整数；它超过 32 位，不要用 `int` 去理解它。
- `size` 接受 `"480x1080"` 形式，单个数表示正方形；范围 64–4096（超出会被钳制），与命令行一致。
- `fps` 范围 1–1000（超出会被钳制）；`font-size` / `card-font-size` 范围 8–200；`history` 范围 0–20000。

## 节点与对应项

| 配置节点 | 命令行参数 | 环境变量（`PW_LIVE_DANMAKU_` 前缀） | 说明 |
| --- | --- | --- | --- |
| `room` | `--room` | `ROOM` | 房间号 / URL；`official` 源可省略，由身份码的 start 回包给出 |
| `source` | `--source` | `SOURCE` | `web`（默认）或 `official`，见 [official.md](official.md) |
| `official.access-key-id` | `--access-key-id` | `ACCESS_KEY_ID` | 开放平台 AccessKeyId |
| `official.access-key-secret` | `--access-key-secret` | `ACCESS_KEY_SECRET` | 开放平台 AccessKeySecret |
| `official.project-id` | `--project-id` | `PROJECT_ID` | 项目 ID（int64） |
| `official.identity-code` | `--identity-code` | `IDENTITY_CODE` | 主播身份码 |
| `cookie` | `--cookie` | `COOKIE` | 原始 Cookie 头；与 `cookie-file` 互斥 |
| `cookie-file` | `--cookie-file` | `COOKIE_FILE` | 从文件读 cookie；`~` 展开 |
| `font` | `--font` | `FONT` | 字体族回退链 |
| `font-size` | `--font-size` | `FONT_SIZE` | 聊天字号，8–200 |
| `card-font-size` | `--card-font-size` | `CARD_FONT_SIZE` | 卡片字号，8–200 |
| `font-file` | `--font-file` | `FONT_FILE` | 可重复；环境变量用 `:` 分隔多个路径 |
| `entry-merge` | `--entry-merge` | `ENTRY_MERGE` | 入场合并窗口（毫秒，0–3600000，0 关闭） |
| `gift-merge` | `--gift-merge` | `GIFT_MERGE` | 礼物合并窗口（毫秒，0–3600000，0 关闭） |
| `node` | `--node` | `NODE` | PipeWire 节点名 |
| `desc` | `--desc` | `DESC` | OBS 下拉框显示的节点描述 |
| `size` | `--size` | `SIZE` | `WxH`（每边 64–4096） |
| `fps` | `--fps` | `FPS` | 帧率上限（1–1000） |
| `dump` | `--dump` | `DUMP` | 输出一张 PNG 后退出 |
| `count` | `--count` | `COUNT` | 画够 N 行退出 |
| `seconds` | `--seconds` | `SECONDS` | 跑 N 秒退出 |
| `history` | `--history` | `HISTORY` | 历史窗口行数，0 关闭 |
| `history-file` | `--history-file` | `HISTORY_FILE` | 历史文件路径 |
| `history-label` | `--history-label` | `HISTORY_LABEL` | 旧版分割线文字；当前仅解析兼容，不绘制 |
| `ws` | `--ws` | `WS` | 端口（0 关闭）或布尔值 |
| `ws-rtf` | `--ws-rtf` | `WS_RTF` | 布尔值 |
| `tui` | `--tui` | `TUI` | 运行终端界面；与 `overlay` 都不开时默认打开 |
| `overlay` | `--overlay` | `OVERLAY` | 运行 PipeWire 叠加层，可单独或与 TUI 同时运行 |
| `demo` | `--demo` | `DEMO` | 布尔值 |
| `verbose` | `--verbose` | `VERBOSE` | 布尔值 |
| — | `--no-images` | `NO_IMAGES` | 关闭 TUI 头像/图片请求（仅命令行与环境变量） |
| — | `--max-messages` | `MAX_MESSAGES` | TUI 回看行数上限（仅命令行与环境变量） |

环境变量里的布尔值接受 `1/0`、`true/false`、`yes/no`、`on/off`（不区分大小写）。非法值会报错并写明是
哪个环境变量。

`COOKIE` 与 `COOKIE_FILE` 互相覆盖：环境变量只设了其中一个时，会清掉配置文件里另一种形式；两个都设则
保留冲突，由启动检查报告互斥错误。命令行同理：命令行的 `--cookie`/`--cookie-file` 会覆盖配置或环境里
的另一种形式，但同一行里同时给两者仍然报错。

## 运行方式

不再提供 systemd 单元：直播时才启动程序，直接前台运行即可（默认打开 TUI）。需要叠加层时加
`--overlay`（可与 `--tui` 同时使用）；按 `Ctrl-C` / 发送 `SIGTERM` 会停止源会话、调用官方 `end`
接口、关闭 PipeWire 节点并保存历史。

- 配置文件和 cookie 文件都可能有凭据，建议 `chmod 600`。程序不会把 secret 写进日志。
- `SIGINT`、`SIGTERM`、`SIGHUP` 都由程序自身处理，用于优雅收尾。

## 错误处理

配置/环境加载失败时程序在启动前以非零退出码退出，并打印带文件路径或变量名的错误。错误信息不会带出
凭据值。未知节点、节点参数个数不对、类型不对、`source` 不是 `web`/`official`、`project-id` 非正、
环境变量布尔值非法都是硬错误；`size`/`fps`/`font-size`/`history`/`entry-merge`/`gift-merge` 等数值会被钳制到上表范围。
命令行直接给出 `--cookie` 或 `--access-key-secret` 时会在 stderr 打印提示它们可见于 `ps(1)`。
