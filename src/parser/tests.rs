use super::*;

fn p(s: &str) -> Option<ParsedCommand> {
    parse(s)
}

fn cmd(s: &str) -> Command {
    p(s).unwrap_or_else(|| panic!("not a command: {s:?}")).command
}

fn none(s: &str) {
    assert!(p(s).is_none(), "should NOT parse: {s:?} -> {:?}", p(s));
}

fn user(n: &str) -> Option<Target> {
    Some(Target::Username(n.to_string()))
}

const SPACINGS: &[&str] = &["", " ", "  ", "\u{200c}", " \u{200c} "];

#[test]
fn ban_synonyms_case_and_spacing() {
    for alias in ["بن", "ban", "BAN", "Ban", "سیک", "sik", "SiK"] {
        assert_eq!(cmd(alias), Command::Ban { duration: None });
        assert_eq!(cmd(&format!("/{alias}")), Command::Ban { duration: None });
        assert_eq!(cmd(&format!("  {alias}  ")), Command::Ban { duration: None });
    }
}

#[test]
fn unban_variants_all_equal() {
    for t in [
        "حذف بن", "حذفبن", "حذف\u{200c}بن", "حذف  بن", "unban", "UnBan", "UNBAN", "آنبن", "انبن",
        "ح ذ ف ب ن", "/unban",
    ] {
        assert_eq!(cmd(t), Command::Unban, "{t:?}");
    }
    // Latin transliteration from the spec: same command, case-insensitive.
    for t in ["HazfBan", "hazfban", "HAZF BAN", "hazf ban"] {
        assert_eq!(cmd(t), Command::Unban, "{t:?}");
    }
}

#[test]
fn bande_is_not_ban() {
    for t in ["بنده", "بندر", "بنابراین", "بنر", "banner", "bandit", "banana", "kicker", "mutex"] {
        none(t);
    }
}

#[test]
fn whole_message_must_fit() {
    for t in [
        "بن شد", "ban please", "بن کن همه رو", "ban @user and @user2", "سکوت کن", "kick him", "pin this message",
        "قفل کردم", "lock the door", "بن 2", "mute 5",
    ] {
        none(t);
    }
}

#[test]
fn ban_with_duration_and_targets() {
    assert_eq!(p("بن @ali_user").unwrap().target, user("ali_user"));
    assert_eq!(
        p("بن @ali_user 2 ساعت").unwrap(),
        ParsedCommand { command: Command::Ban { duration: Some(7200) }, target: user("ali_user") }
    );
    assert_eq!(
        p("بن 2 ساعت @ali_user").unwrap(),
        ParsedCommand { command: Command::Ban { duration: Some(7200) }, target: user("ali_user") }
    );
    assert_eq!(
        p("ban 123456789 1d").unwrap(),
        ParsedCommand { command: Command::Ban { duration: Some(86_400) }, target: Some(Target::Id(123456789)) }
    );
    assert_eq!(
        p("بن ۱۲۳۴۵۶۷۸۹").unwrap(),
        ParsedCommand { command: Command::Ban { duration: None }, target: Some(Target::Id(123456789)) }
    );
    assert_eq!(cmd("بن بیست و چهار ساعت"), Command::Ban { duration: Some(86_400) });
    assert_eq!(cmd("بن 30m"), Command::Ban { duration: Some(1800) });
    assert_eq!(cmd("بن2h"), Command::Ban { duration: Some(7200) });
    assert_eq!(p("بن").unwrap().target, None);
}

#[test]
fn number_without_unit_is_rejected() {
    for t in ["بن 2", "بن ۲", "سکوت 30", "mute 10", "ban 1h x", "بن ساعت", "بن بیست", "restrain link 5"] {
        none(t);
    }
}

#[test]
fn id_that_looks_like_duration() {
    // 12345 followed by a unit is a duration, not an id
    assert_eq!(
        p("بن 12345 ساعت").unwrap(),
        ParsedCommand { command: Command::Ban { duration: Some(12345 * 3600) }, target: None }
    );
}

#[test]
fn mute_unmute() {
    for a in ["سکوت", "mute", "خفه"] {
        assert_eq!(cmd(a), Command::Mute { duration: None });
        assert_eq!(cmd(&format!("{a} 10 دقیقه")), Command::Mute { duration: Some(600) });
        assert_eq!(cmd(&format!("{a} 10m")), Command::Mute { duration: Some(600) });
    }
    for a in ["حذف سکوت", "حذفسکوت", "unmute", "UNMUTE"] {
        assert_eq!(cmd(a), Command::Unmute);
    }
    assert_eq!(p("unmute @sample_u").unwrap().target, user("sample_u"));
}

#[test]
fn kick() {
    for a in ["اخراج", "kick", "KICK", "/kick"] {
        assert_eq!(cmd(a), Command::Kick);
    }
    assert_eq!(p("kick @sample_u").unwrap().target, user("sample_u"));
    none("kick 5 ساعت");
}

#[test]
fn warns() {
    assert_eq!(cmd("اخطار"), Command::Warn { reason: None });
    assert_eq!(cmd("warn spam"), Command::Warn { reason: Some("spam".into()) });
    assert_eq!(cmd("اخطار تبلیغات نکن"), Command::Warn { reason: Some("تبلیغات نکن".into()) });
    let w = p("warn @sample_u تبلیغ").unwrap();
    assert_eq!(w.target, user("sample_u"));
    assert_eq!(w.command, Command::Warn { reason: Some("تبلیغ".into()) });
    assert_eq!(cmd("حذف اخطار"), Command::Unwarn);
    assert_eq!(cmd("unwarn"), Command::Unwarn);
    assert_eq!(cmd("ریست اخطار"), Command::ResetWarn);
    assert_eq!(cmd("ریست‌اخطار"), Command::ResetWarn);
    assert_eq!(cmd("resetwarn"), Command::ResetWarn);
    assert_eq!(cmd("reset warn"), Command::ResetWarn);
}

#[test]
fn deletion() {
    for a in ["حذف", "del", "DEL", "delete"] {
        assert_eq!(cmd(a), Command::DelReply);
        assert_eq!(cmd(&format!("{a} 5")), Command::DelN(5));
        assert_eq!(cmd(&format!("{a} ۱۰")), Command::DelN(10));
        assert_eq!(cmd(&format!("{a}5")), Command::DelN(5));
    }
    assert_eq!(cmd("حذف 1000"), Command::DelN(1000));
    none("حذف 0");
    none("حذف 1001");
    none("حذف 5 6");
    none("حذف -3");
    none("حذف abc");
    assert_eq!(cmd("حذف همه"), Command::DelAll);
    assert_eq!(cmd("delall"), Command::DelAll);
    assert_eq!(p("حذف همه @sample_u").unwrap().target, user("sample_u"));
    assert_eq!(p("delall 987654321").unwrap().target, Some(Target::Id(987654321)));
}

#[test]
fn pins() {
    assert_eq!(cmd("سنجاق"), Command::Pin);
    assert_eq!(cmd("pin"), Command::Pin);
    assert_eq!(cmd("حذف پین"), Command::Unpin);
    assert_eq!(cmd("حذف سنجاق"), Command::Unpin);
    assert_eq!(cmd("unpin"), Command::Unpin);
    for t in ["برداشتن همه پین ها", "برداشتن همه پینها", "برداشتن‌همه‌پین‌ها", "unpinall", "unpin all", "حذف همه پین ها"] {
        assert_eq!(cmd(t), Command::UnpinAll, "{t}");
    }
    none("pin it");
}

#[test]
fn roles() {
    assert_eq!(cmd("تنظیم مدیر"), Command::SetRole(Role::Admin));
    assert_eq!(cmd("تنظیم ادمین @sample_u"), Command::SetRole(Role::Admin));
    assert_eq!(cmd("set admin"), Command::SetRole(Role::Admin));
    assert_eq!(cmd("تنظیم سودو"), Command::SetRole(Role::Sudo));
    assert_eq!(cmd("setsudo"), Command::SetRole(Role::Sudo));
    assert_eq!(cmd("تنظیم ویژه"), Command::SetRole(Role::Vip));
    assert_eq!(cmd("set vip"), Command::SetRole(Role::Vip));
    assert_eq!(cmd("عزل"), Command::Demote);
    assert_eq!(cmd("demote"), Command::Demote);
    assert_eq!(p("عزل 123456").unwrap().target, Some(Target::Id(123456)));
    none("تنظیم");
    none("تنظیم کاربر");
}

#[test]
fn locks() {
    let cases: &[(&str, LockType)] = &[
        ("لینک", LockType::Link),
        ("link", LockType::Link),
        ("فوروارد", LockType::Forward),
        ("forward", LockType::Forward),
        ("عکس", LockType::Photo),
        ("photo", LockType::Photo),
        ("ویدیو", LockType::Video),
        ("video", LockType::Video),
        ("گیف", LockType::Gif),
        ("gif", LockType::Gif),
        ("استیکر", LockType::Sticker),
        ("sticker", LockType::Sticker),
        ("ویس", LockType::Voice),
        ("voice", LockType::Voice),
        ("ویس و ویدیو مسیج", LockType::Voice),
        ("فایل", LockType::File),
        ("file", LockType::File),
        ("نظرسنجی", LockType::Poll),
        ("poll", LockType::Poll),
        ("منشن", LockType::Mention),
        ("تگ", LockType::Mention),
        ("mention", LockType::Mention),
    ];
    for (name, ty) in cases {
        assert_eq!(cmd(&format!("قفل {name}")), Command::Lock(*ty), "{name}");
        assert_eq!(cmd(&format!("lock {name}")), Command::Lock(*ty), "{name}");
        assert_eq!(cmd(&format!("بازکردن {name}")), Command::Unlock(*ty), "{name}");
        assert_eq!(cmd(&format!("باز کردن {name}")), Command::Unlock(*ty), "{name}");
        assert_eq!(cmd(&format!("unlock {name}")), Command::Unlock(*ty), "{name}");
    }
    none("قفل");
    none("قفل چیزی");
    none("lock");
    none("unlock");
    assert_eq!(cmd("لیست قفل ها"), Command::LockList);
    assert_eq!(cmd("لیست قفل‌ها"), Command::LockList);
    assert_eq!(cmd("lock list"), Command::LockList);
    assert_eq!(cmd("locklist"), Command::LockList);
}

#[test]
fn group_lock() {
    for t in ["قفل گروه", "قفل‌گروه", "lock group", "LOCKGROUP"] {
        assert_eq!(cmd(t), Command::LockGroup, "{t}");
    }
    for t in ["بازکردن گروه", "باز کردن گروه", "unlock group", "unlockgroup"] {
        assert_eq!(cmd(t), Command::UnlockGroup, "{t}");
    }
}

#[test]
fn auto_lock() {
    assert_eq!(cmd("قفل خودکار 22:30 تا 07:30"), Command::AutoLock(AutoLockArg::Range(22 * 60 + 30, 7 * 60 + 30)));
    assert_eq!(cmd("قفل خودکار ۲۲:۳۰ تا ۰۷:۳۰"), Command::AutoLock(AutoLockArg::Range(1350, 450)));
    assert_eq!(cmd("autolock 23:00 to 06:00"), Command::AutoLock(AutoLockArg::Range(1380, 360)));
    assert_eq!(cmd("autolock 1:00-5:00"), Command::AutoLock(AutoLockArg::Range(60, 300)));
    assert_eq!(cmd("قفل خودکار خاموش"), Command::AutoLock(AutoLockArg::Off));
    assert_eq!(cmd("autolock off"), Command::AutoLock(AutoLockArg::Off));
    assert_eq!(cmd("قفل خودکار"), Command::AutoLock(AutoLockArg::Default));
    assert_eq!(cmd("قفل خودکار روشن"), Command::AutoLock(AutoLockArg::Default));
    none("قفل خودکار 25:00 تا 07:00");
    none("قفل خودکار 22:60 تا 07:00");
    none("قفل خودکار 22:30 تا 22:30");
    none("قفل خودکار 22:30");
    none("قفل خودکار سلام");
}

#[test]
fn restrain() {
    assert_eq!(
        p("محدود لینک @sample_u").unwrap(),
        ParsedCommand { command: Command::Restrain { kind: LockType::Link, duration: None }, target: user("sample_u") }
    );
    assert_eq!(
        p("restrain sticker 2h").unwrap(),
        ParsedCommand { command: Command::Restrain { kind: LockType::Sticker, duration: Some(7200) }, target: None }
    );
    assert_eq!(
        p("محدود گیف @sample_u 3 ساعت").unwrap().command,
        Command::Restrain { kind: LockType::Gif, duration: Some(10_800) }
    );
    assert_eq!(
        p("محدود ویس و ویدیو مسیج 1d").unwrap().command,
        Command::Restrain { kind: LockType::Voice, duration: Some(86_400) }
    );
    none("محدود");
    none("محدود چیزی");
    none("محدود لینک 5");
    assert_eq!(cmd("حذف محدودیت"), Command::Unrestrain { kind: None });
    assert_eq!(cmd("حذف محدودیت لینک"), Command::Unrestrain { kind: Some(LockType::Link) });
    assert_eq!(cmd("unrestrain photo"), Command::Unrestrain { kind: Some(LockType::Photo) });
    assert_eq!(p("unrestrain @sample_u photo").unwrap().target, user("sample_u"));
    none("حذف محدودیت چیزی");
    assert_eq!(cmd("لیست محدودیت"), Command::RestrainList);
    assert_eq!(cmd("لیست محدودیت ها"), Command::RestrainList);
    assert_eq!(cmd("restrain list"), Command::RestrainList);
    assert_eq!(p("لیست محدودیت @sample_u").unwrap().target, user("sample_u"));
}

#[test]
fn start_requires_slash() {
    assert_eq!(cmd("/start"), Command::Start);
    assert_eq!(cmd("/start@WardenBot"), Command::Start);
    assert_eq!(cmd("/START"), Command::Start);
    none("start");
    none("/start now");
}

#[test]
fn slash_with_bot_suffix() {
    assert_eq!(cmd("/ban@WardenBot"), Command::Ban { duration: None });
    assert_eq!(
        p("/mute@WardenBot @sample_u 5m").unwrap(),
        ParsedCommand { command: Command::Mute { duration: Some(300) }, target: user("sample_u") }
    );
    assert_eq!(cmd("/del@WardenBot 7"), Command::DelN(7));
}

#[test]
fn not_commands() {
    for t in [
        "", "   ", "سلام", "hello", "hi there", "چطوری؟", "😀", "بن", // last one is a command, removed below
    ] {
        if t == "بن" {
            continue;
        }
        none(t);
    }
    none(&"بن ".repeat(400));
}

#[test]
fn spacing_variants_for_every_alias() {
    // Every multi-word alias must match with any spacing between its letters.
    let words = [
        ("حذف", "بن", Command::Unban),
        ("حذف", "سکوت", Command::Unmute),
        ("حذف", "اخطار", Command::Unwarn),
        ("ریست", "اخطار", Command::ResetWarn),
        ("حذف", "همه", Command::DelAll),
        ("حذف", "پین", Command::Unpin),
        ("قفل", "گروه", Command::LockGroup),
        ("بازکردن", "گروه", Command::UnlockGroup),
    ];
    for (a, b, expect) in words {
        for sp in SPACINGS {
            let text = format!("{a}{sp}{b}");
            assert_eq!(cmd(&text), expect, "{text:?}");
        }
    }
}

#[test]
fn digits_everywhere() {
    for (digits, v) in [("۵", 5u32), ("٥", 5), ("5", 5), ("۱۲", 12), ("۱۰۰", 100)] {
        assert_eq!(cmd(&format!("حذف {digits}")), Command::DelN(v));
    }
}

#[test]
fn target_forms_by_command() {
    for c in ["unban", "kick", "unmute", "unwarn", "resetwarn", "demote", "delall"] {
        assert!(p(&format!("{c} @sample_u")).unwrap().target.is_some(), "{c}");
        assert!(p(&format!("{c} 123456")).unwrap().target.is_some(), "{c}");
        assert!(p(c).unwrap().target.is_none(), "{c}");
        none(&format!("{c} sample_u")); // bare username without @ is rejected
        none(&format!("{c} @ab"));
    }
}
