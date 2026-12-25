use crate::model::{Fragment, Message, MsgKind, UserType};

pub fn demo_messages() -> Vec<Message> {
    let mut out = Vec::new();
    let plain = [
        ("博丽灵梦", UserType::Normal, "DU↗DU→DU↗DU↓ Max Verstappen"),
        ("Jim Hacker", UserType::Moderator, "Remember... no Russian"),
        ("Makarov", UserType::Normal, "🔨⚓ 我不做人了，JOJO"),
        ("Rick Astley", UserType::Member, "🎉 让我看看"),
        ("孙悟空", UserType::Normal, "🎉 23333"),
        (
            "哈基米",
            UserType::Normal,
            "⚓ <img src=1 onerror=\"alert('CHECK YOUR CODE')\">",
        ),
        ("五条悟", UserType::Normal, "<script>alert(\"CHECK YOUR CODE\")</script>"),
        ("長崎そよ", UserType::Normal, "逃げるんだよ！"),
    ];
    for (user, ty, text) in plain {
        let mut m = Message::default();
        m.user = user.into();
        m.user_type = ty;
        m.parts.push(Fragment::text(text));
        out.push(m);
    }
    let mut sub = Message::default();
    sub.kind = MsgKind::Membership;
    sub.user = "xfgryujk".into();
    sub.amount = "舰长 · CN¥198".into();
    sub.guard_level = 3;
    out.push(sub);

    let mut gift = Message::default();
    gift.kind = MsgKind::Gift;
    gift.user = "氧***".into();
    gift.parts.push(Fragment::verb("投喂 "));
    gift.parts.push(Fragment::emote("人气票", "", 0));
    gift = gift.with_count(3);
    out.push(gift);

    let mut entry = Message::default();
    entry.kind = MsgKind::Entry;
    entry.user = "十四的茶".into();
    entry.parts.push(Fragment::text("进入了直播间"));
    out.push(entry);

    let mut like = Message::default();
    like.kind = MsgKind::Like;
    like.user = "strangeLex".into();
    like.parts.push(Fragment::text("为主播点赞了"));
    out.push(like);

    let mut follow = Message::default();
    follow.kind = MsgKind::Follow;
    follow.user = "十四的茶".into();
    follow.parts.push(Fragment::text("关注了主播"));
    out.push(follow);

    let mut share = Message::default();
    share.kind = MsgKind::Share;
    share.user = "懿曙".into();
    share.parts.push(Fragment::text("分享了直播间"));
    out.push(share);

    let mut paid = Message::default();
    paid.kind = MsgKind::Paid;
    paid.user = "五条悟".into();
    paid.amount = "CN¥30".into();
    paid.amount_value = 30;
    paid.duration_ms = 60_000;
    paid.parts.push(Fragment::text("已经没有什么可怕的了"));
    out.push(paid);

    out
}
