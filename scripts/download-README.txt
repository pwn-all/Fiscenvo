Fiscenvo: accounting, UAE VAT and e-invoicing on your own computer (beta)
=========================================================================

Start
  Windows:  double-click fiscenvo.exe. If SmartScreen says "Windows protected your PC", choose
            "More info", then "Run anyway" (the program is not yet code-signed).
  macOS:    double-click fiscenvo. If macOS says it cannot check the developer, open System
            Settings, Privacy & Security, and choose "Open Anyway" (Fiscenvo is not yet notarized).
  Linux:    run ./fiscenvo in a terminal (as your normal user, not root). Needs glibc 2.36 or later
            (Ubuntu 24.04, Debian 12, Fedora 37 or newer).

  The first start sets up the database (up to a minute), then opens Fiscenvo in your browser at
  http://localhost:<port>. Keep the window open while you work; close it or press Ctrl+C to stop.
  Starting it again while it runs just opens the browser.

Your data
  Windows:  %APPDATA%\Fiscenvo
  macOS:    ~/Library/Application Support/Fiscenvo
  Linux:    ~/.local/share/fiscenvo ($XDG_DATA_HOME/fiscenvo)
  config.json there holds the database password and the program's keys: keep the folder private.

Backups are your job
  Stop Fiscenvo and copy the whole data folder somewhere else (another disk, encrypted), and download
  a backup of each company in Settings, Import / Export. Keep each company's recovery key on paper.

Other devices
  Only this computer can open Fiscenvo until you choose otherwise in Settings, Preferences,
  "Who can open Fiscenvo" (your network with its own certificate, or the internet behind your https
  tunnel or proxy).

Check this download
  Every release lists SHA-256 checksums signed by the release workflow: see
  https://github.com/pwn-all/Fiscenvo/blob/main/docs/RELEASES.md

Fiscenvo is free software under the GNU AGPL 3.0 or later; it includes PostgreSQL (PostgreSQL License).
https://github.com/pwn-all/Fiscenvo

---

Fiscenvo: المحاسبة وضريبة القيمة المضافة والفوترة الإلكترونية في الإمارات على جهازك (نسخة تجريبية)

التشغيل: انقر مرتين على البرنامج. في Windows إذا ظهرت رسالة SmartScreen اختر «مزيد من المعلومات» ثم «تشغيل على أي حال».
في macOS افتح إعدادات النظام، الخصوصية والأمان، واختر «فتح على أي حال». يفتح Fiscenvo في متصفحك؛ أبقِ النافذة مفتوحة
أثناء العمل، وأغلقها أو اضغط Ctrl+C للإيقاف.

بياناتك في مجلد التطبيق المذكور أعلاه. النسخ الاحتياطي مسؤوليتك: أوقف Fiscenvo وانسخ المجلد كاملًا إلى مكان آخر،
ونزّل نسخة احتياطية لكل شركة من الإعدادات، استيراد / تصدير، واحتفظ بمفتاح الاسترداد لكل شركة على الورق.
