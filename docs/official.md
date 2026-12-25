# B 站开放平台接入（官方 API）

除了默认的直播间网页 WebSocket，程序还可以走 **B 站直播开放平台**（互动玩法）的官方 API。
两条路最终都产出同一个 `Message` 模型，TUI、叠加层、历史、`--ws` 推送、礼物/入场合并完全共用。

## 需要什么

在 [直播开放平台](https://open-live.bilibili.com/document/) 入驻并创建项目后，会得到四样东西：

| 名称 | 配置项 | 环境变量 |
| --- | --- | --- |
| AccessKeyId | `official.access-key-id` | `PW_LIVE_DANMAKU_ACCESS_KEY_ID` |
| AccessKeySecret | `official.access-key-secret` | `PW_LIVE_DANMAKU_ACCESS_KEY_SECRET` |
| 项目 ID（`app_id`，int64） | `official.project-id` | `PW_LIVE_DANMAKU_PROJECT_ID` |
| 主播身份码（`code`） | `official.identity-code` | `PW_LIVE_DANMAKU_IDENTITY_CODE` |

身份码在 <https://play-live.bilibili.com/> 右下角的「身份码」标签里获取。未上架的项目只能连接开发者自己的
直播间（平台错误码 5004 / 5011）。四个值缺一不可，缺了会在启动时报错。

把 `source` 设为 `"official"` 即可启用：

```kdl
room "1746707149"          // 可选：不写也行，start 回包会给出主播房间号
source "official"

official {
    access-key-id "..."
    access-key-secret "..."
    project-id 3548765272538059
    identity-code "..."
}
```

也可以用命令行 `--source official --access-key-id ...`，但 `--access-key-secret` 会出现在 `ps(1)` 里，
程序会打印警告；推荐放在 `chmod 600` 的配置文件或环境变量里。默认的 `source` 仍是 `web`，不写
`source` 时行为与以前完全一致；`web` 源下的 `--cookie` / `--cookie-file` 对 `official` 源不生效。

## 生命周期

程序在 tokio 任务里按官方文档的顺序运行：

1. **开启项目** `POST https://live-open.biliapi.com/v2/app/start`，请求体
   `{"code": "<身份码>", "app_id": <项目ID>}`。返回 `game_info.game_id`、`websocket_info.auth_body`、
   多个 `websocket_info.wss_link` 和 `anchor_info`（含真实 `room_id`）。
2. **建立长连**：按 `wss_link` 的顺序连接（失败自动换下一个集群），发送 `Version=0, Operation=7`
   的鉴权包，body 就是 `auth_body`；收到 `{"code":0}` 表示鉴权成功。
3. **两个心跳**（各 20 秒，由 tokio 定时器驱动）：
   - WebSocket 心跳：`Version=0, Operation=2`，body 为空；
   - 项目心跳：`POST /v2/app/heartbeat`，body `{"game_id":"..."}`。互动玩法 60 秒、插件/工具 180 秒
     没有项目心跳，平台会关闭场次并停止推流。
4. **关闭项目** `POST /v2/app/end`，body `{"app_id": ..., "game_id": "..."}`。**每场会话结束都会调用**：
   正常退出、`--count` / `--seconds`、断线、心跳失败、异常都会在回到重连循环前收尾，不会把未关闭的
   场次留在平台上（否则会影响道具投放和下一场开启）。

所有 HTTP 请求都是 POST + JSON，并按文档用 HMAC-SHA256 对 6 个 `x-bili-*` 头签名；
签名向量由 `src/official.rs` 内的 Rust 单元测试钉住。项目 ID 用 `int64` 保存与发送，不会在 32 位
溢出的情况下被截断。连接失败、断线或心跳失败后按指数退避（1 秒起，最长 30 秒）自动重连并重新
`start`；`LIVE_OPEN_PLATFORM_INTERACTION_END` 表示平台结束了当前场次，程序会停止并收尾。

## 事件映射

长连推来的 `LIVE_OPEN_PLATFORM_*` JSON 命令映射到面板的行：

| 平台命令 | 面板类型 | 主要字段 |
| --- | --- | --- |
| `LIVE_OPEN_PLATFORM_DM` | 聊天 | `uname`、`uface`、`msg`、`timestamp`；`dm_type=1` 且 `emoji_img_url` 非空时画成表情片段；`is_admin=1` 标记房管，`guard_level>0` 标记大航海 |
| `LIVE_OPEN_PLATFORM_SEND_GIFT` | 礼物 | `uname`、`uface`、`gift_id`、`gift_name`、`gift_num`、`gift_icon`、`timestamp`；按 `gift_id + gift_name` 参与礼物合并 |
| `LIVE_OPEN_PLATFORM_SUPER_CHAT` | 醒目留言（置顶卡片） | `uname`、`uface`、`message`、`rmb`、`start_time`、`end_time`（停留时长）、`guard_level` |
| `LIVE_OPEN_PLATFORM_GUARD` | 上舰卡片 | `user_info.uname/uface`、`guard_level`（1 总督 / 2 提督 / 3 舰长）、`price`（金瓜子，1000 = 1 元） |
| `LIVE_OPEN_PLATFORM_LIKE` | 点赞 | `uname`、`uface`、`like_text`、`timestamp` |
| `LIVE_OPEN_PLATFORM_LIVE_ROOM_ENTER` | 入场（合并成一行） | `uname`、`timestamp`；按 `--entry-merge` 合并 |

以下命令不画行，只记录到 `last event`：`LIVE_OPEN_PLATFORM_DM_MIRROR`（跨房弹幕，平台明确建议不显示
发送人）、`LIVE_OPEN_PLATFORM_LIVE_START` / `LIVE_END`、`LIVE_OPEN_PLATFORM_SUPER_CHAT_DEL`。
`LIVE_OPEN_PLATFORM_INTERACTION_END` 表示当前 `game_id` 已失效、平台停止推流：程序记录状态并停止，
随后照常调用 end 接口收尾。

与网页源相比：

- 官方源不需要 cookie，也不会对昵称打码；
- 官方文档没有关注 / 分享 / 跨房这类事件，它们不会出现在 `official` 源的画面里；
- 官方表情弹幕只给 `emoji_img_url`，没有网页源 `extra.emots` 的 token 表；
- 官方 `room_id` 以身份码关联的直播间为准；如果配置里也写了 `room` 且与 `start` 回包不一致，
  `--verbose` 会打印警告。

## 排错

- `code 4001/4002`：AccessKeyId/Secret 或签名不对；`4003/4004`：本机时间偏差超过 10 分钟或 nonce 重复；
  `4007`：IP 白名单；`5004/5011`：项目未上架，只能连开发者自己的直播间；`7002`：该房间已有同项目的
  互动玩法在运行（确认没有残留进程，或上一场没有正常 end，等一分钟）；`7003`：场次已过期（心跳断了）；
  `7007`：身份码不对；`8002`：项目 ID 或权限不对。
- 用 `-v` 可以看到 `[source] status: ...`、`[source] connected: official room ...` 等状态；
  鉴权失败/心跳失败/连接失败会写进 TUI 状态栏并触发退避重连。
- 开放平台请求的是官方线上地址 `https://live-open.biliapi.com`（不是 `open-live.bilibili.com`，后者是文档站）。
- 不需要 cookie 时，`cookie-file` 配了也不会读取，避免把无关文件缺失变成启动失败。
