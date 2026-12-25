# 凭据

B 站的未登录连接拿得到弹幕正文、颜色、头像和表情，但会对**昵称**打码（`LOG_IN_NOTICE` 原文
`为保护用户隐私，未登录无法查看他人昵称`）。要真昵称就得带 cookie。

打码**不是全局的**：同一条匿名连接上，`INTERACT_WORD_V2` 的 110 条里 106 条昵称被打码，而
`LIKE_INFO_V3_CLICK` 的 6 条**全部**是实名，`ENTRY_EFFECT` 的 18 条也全部实名。所以未登录时画面上
仍然会有几个真名。实测数字与理由见 [internals.md](internals.md#两个反直觉的实测结果)。

## 怎么拿

浏览器 devtools → Network → 任意一个发往 B 站的请求 → Request Headers → Cookie，拷成
`SESSDATA=...; bili_jct=...; DedeUserID=...` 这样的字符串，存成文件：

```bash
mkdir -p ~/.config/pw-live-danmaku
printf '%s' 'SESSDATA=...; bili_jct=...; DedeUserID=...' > ~/.config/pw-live-danmaku/cookie
chmod 600 ~/.config/pw-live-danmaku/cookie
./pw-live-danmaku --room 545068 --cookie-file ~/.config/pw-live-danmaku/cookie
```

只需要 `SESSDATA` 就能显示昵称；其余字段是 B 站自己的前端也在带的，照抄即可。

## 两种给法

| 参数 | 值的来源 | 会不会进 `ps(1)` |
| --- | --- | --- |
| `--cookie-file PATH` | 文件，可 `chmod 600` | 不会，只传路径 |
| `--cookie STR` | 命令行 | **会**，任何本地用户都能读到，所以程序会打印警告 |

**推荐 `--cookie-file`。** 两者互斥，同时给是非零退出码。两种方式下 cookie **都不会被写进日志**，
也不会出现在任何错误信息里。

## 路径写法

`--cookie-file` 与配置里的 `cookie-file` 都支持开头的 `~`（程序自己展开为 `$HOME`）。配置文件
本身可能有凭据，建议和 cookie 文件一样保持 `chmod 600`。不再提供 systemd 单元。

## 退出码

`--room` 缺失、`--cookie` 与 `--cookie-file` 同时给、cookie 文件读不到，都返回非零退出码，
**绝不会返回 0**——否则 systemd 的重启策略下会变成静默重启循环并报告 SUCCESS。同样的道理适用于
未知的命令行参数：那不是请求帮助，是参数错误。

## Twitch 侧

Twitch 的 EventSub 读聊天要求用户自带带 `user:read:chat` 的 token，属于同一类「用户自带凭据」的
口子。实现尚未落地，见 README 的「未做的事」。

仓库里的 `.gitleaks.toml` 沿用 gitleaks 默认规则，只额外放行了三个 B 站公开、每日轮换的 WBI key
（它们是签名回归向量，不是凭据）；`.gitignore` 里也排除了 `*.cookie` 与 `cookie.txt`。
**会话 cookie 不要提交进仓库。**