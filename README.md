# Warden (v4)

Telegram group moderation bot with an AI assistant (Qwen proxy), written in Rust.
ربات مدیریت گروه تلگرام با دستیار هوش مصنوعی، نوشته‌شده با Rust.

---

## English

### What it does
- Persian/English commands (ban, mute, warn, delete, pin, roles, locks, restrains, auto-lock) — see the table below.
- Roles: `User < Vip < Admin < Sudo < Owner`. Owner/sudo come from env and are seeded on start.
- Group lock uses `setChatPermissions`; message deletion is only a backup.
- AI answers when someone replies to the bot or mentions it (group: live message edits; private chat with owner/sudo: `sendMessageDraft` streaming with a stop button).
- `@bot خلاصه …` / `@bot تحلیل …` (Admin+) summarises recent group messages in several stages.
- Stored messages are purged after 30 days.
- Group mode: by default the bot works only in `GROUP_CHAT_ID`. Owner/sudo can send `/kkk` in the bot's private chat to let it work in every group, and `/offkkk` to go back to the main group only (stored in the `bot_flags` table, survives restarts).

### Architecture
Single crate. The Telegram Bot API is called directly with `reqwest` (teloxide's stable release lacks drafts/rich messages). The AI backend sits behind the `LlmProvider` trait, so the unofficial Qwen proxy can be swapped for any OpenAI-compatible API.

```
src/ main.rs      entry point + config, state, perms, scheduler, health (inline modules)
     parser.rs    pure command parser: aliases, duration, normalize, target (+ tests)
     commands.rs  command execution: moderation, warns, messages, pins, roles, locks, restrain
     handlers.rs  per-message pipeline, enforce, ai_chat, analysis
     db.rs        sqlx queries (users, roles, messages, warns, settings, restrictions)
     ai.rs        provider trait, Qwen client, key rotation, SSE, streaming delivery, analysis
     tg.rs        minimal Bot API client and types
     prompts/     system_chat.txt, system_analysis.txt (fill these in; '#' lines are ignored)
migrations/       run automatically on start
```

### Environment
See `.env.example`. Required: `BOT_TOKEN`, `DATABASE_URL`, `GROUP_CHAT_ID`, `QWEN_BASE_URL`, `QWEN_KEYS`.

### Local run / tests
```bash
cp .env.example .env   # fill it in
cargo run
# DB integration tests run only when TEST_DATABASE_URL is set:
TEST_DATABASE_URL=postgres://postgres@localhost/warden_test cargo test
```

---

## فارسی: راه‌اندازی کامل فقط با موبایل (Termux)

### ۱) گرفتن توکن و آیدی‌ها
۱. در تلگرام به `@BotFather` بروید، `/newbot` بزنید و توکن را بردارید.
۲. در همان‌جا `/setprivacy` → `Disable` را بزنید تا ربات همه‌ی پیام‌های گروه را ببیند.
۳. ربات را به گروه اضافه و **ادمین** کنید با این دسترسی‌ها:
`Delete messages`، `Ban users`، `Pin messages`، و تغییر مجوزهای گروه (برای قفل گروه).
۴. آیدی گروه را پیدا کنید (مثلاً با فوروارد یک پیام گروه به `@RawDataBot`). آیدی سوپرگروه با `-100` شروع می‌شود.

### ۲) ابزارها در Termux
```bash
pkg update && pkg install git nodejs
npm install -g @railway/cli
railway login --browserless
```

### ۳) گذاشتن کد روی گیت‌هاب
یک ریپوی خصوصی در گیت‌هاب بسازید و کد را push کنید:
```bash
cd warden
git init && git add . && git commit -m "warden v4"
git branch -M main
git remote add origin https://github.com/<USERNAME>/warden.git
git push -u origin main
```
برای push به‌جای رمز از `Personal access token` گیت‌هاب استفاده کنید.

### ۴) ساخت سرویس‌ها روی Railway (Infrastructure as Code)
فایل‌های قدیمی `railway.toml`/`railway.json` منسوخ شده‌اند؛ این پروژه از `.railway/railway.ts` استفاده می‌کند.
```bash
npm install            # پکیج railway برای خواندن railway.ts
railway init           # ساخت پروژه‌ی جدید
railway config plan    # پیش‌نمایش: سرویس warden + دیتابیس postgres
railway config apply
```

### ۵) متغیرهای محرمانه
```bash
railway service warden
railway variables --set "BOT_TOKEN=..." --set "GROUP_CHAT_ID=-100..." \
  --set "QWEN_BASE_URL=https://..." --set "QWEN_KEYS=k1,k2" \
  --set "OWNER_ID=..." --set "SUDO_IDS=..."
```
`DATABASE_URL` خودکار به دیتابیس وصل می‌شود.

### ۶) اتصال ریپو و دیپلوی
در اپ یا سایت Railway: سرویس `warden` ← `Settings` ← `Source` ← ریپوی گیت‌هاب را وصل کنید.
Railway چون `Dockerfile` را در ریشه می‌بیند، با آن می‌سازد. از این به بعد هر push به `main` خودکار دیپلوی می‌شود.

### ۷) سیستم‌پرامپت‌ها
محتوای `src/prompts/system_chat.txt` و `src/prompts/system_analysis.txt` را خودتان بنویسید.
خطوطی که با `#` شروع می‌شوند نادیده گرفته می‌شوند.

### عیب‌یابی
- **خطای 409 در لاگ:** دو نمونه هم‌زمان polling می‌کنند. تعداد replica باید ۱ باشد و ربات را جای دیگری (مثلاً لوکال) اجرا نکنید. حین دیپلوی ممکن است چند ثانیه دیده شود.
- **ربات پیام‌ها را نمی‌بیند:** حالت privacy در BotFather را خاموش کنید و ربات را یک بار از گروه حذف و دوباره اضافه کنید.
- **قفل گروه اعمال نمی‌شود:** ربات دسترسی `Ban users` / تغییر مجوزها ندارد.
- **«نمی‌توانم…» برای بن/سکوت:** کاربر ادمین یا مالک تلگرامی گروه است؛ تلگرام اجازه نمی‌دهد.
- **هوش مصنوعی جواب نمی‌دهد:** `QWEN_BASE_URL` و `QWEN_KEYS` را چک کنید؛ پروکسی غیررسمی است و ممکن است قطع شود.
- **سلامت سرویس:** آدرس `/health` باید `ok` برگرداند.

---

## دستورها

هدف دستورها با ریپلای، `@username` (فقط کاربرانی که ربات دیده) یا آیدی عددی مشخص می‌شود. مدت: `۲ ساعت`، `بیست و چهار ساعت`، `30m`، `2h`، `1d`.

| دستور | انگلیسی | حداقل نقش |
|---|---|---|
| بن [مدت] / سیک | ban | ADMIN |
| حذف بن | unban | ADMIN |
| اخراج | kick | ADMIN |
| سکوت [مدت] / خفه | mute | ADMIN |
| حذف سکوت | unmute | ADMIN |
| اخطار [دلیل] | warn | ADMIN |
| حذف اخطار / ریست اخطار | unwarn / resetwarn | ADMIN |
| حذف (ریپلای) / حذف N | del / del N | ADMIN |
| حذف همه | delall | SUDO |
| سنجاق / حذف پین / برداشتن همه پین‌ها | pin / unpin / unpinall | ADMIN |
| تنظیم ویژه | set vip | ADMIN |
| تنظیم مدیر | set admin | SUDO |
| تنظیم سودو | set sudo | OWNER |
| عزل | demote | بالاتر از هدف |
| قفل / بازکردن [نوع]، لیست قفل‌ها | lock / unlock / lock list | ADMIN |
| قفل گروه / بازکردن گروه | lock group / unlock group | ADMIN |
| قفل خودکار HH:MM تا HH:MM / خاموش | autolock | SUDO |
| `/kkk` (فقط در پیوی ربات) | روشن‌کردن کار در هر گروه | SUDO |
| `/offkkk` (فقط در پیوی ربات) | فقط گروه اصلی (پانیک) | SUDO |
| محدود [نوع] [مدت] / حذف محدودیت / لیست محدودیت | restrain / unrestrain | ADMIN |

انواع: لینک، فوروارد، عکس، ویدیو، گیف، استیکر، ویس، فایل، نظرسنجی، منشن.
