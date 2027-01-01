---
source_hash: db2bae11fa9c
---
# Порівняння CashPilotClub з іншими { #how-cashpilot-compares }

Ця сторінка порівнює CashPilotClub з іншими відкритими проєктами, які запускають кілька застосунків пасивного доходу в Docker. Ми перевірили кожен проєкт 2026-12-09: його найновіші коміт і випуск, його зірки та недіючих провайдерів, яких він досі запускає. Того ж дня ми також заново прочитали кожну клітинку IGM і CashFactory. Стовпці money4band і доповнень HA описують названі нижче випуски, які ми прочитали 2026-11-04. Стовпець CashPilotClub ми прочитали 2026-11-28, а стовпець InternetIncome — 2026-12-09. Кожна клітинка про інший проєкт посилається на файл, з якого вона взята, на фіксованому коміті, тож ви можете перевірити це самі. Якщо клітинка неправильна або застаріла, будь ласка, [створіть issue](https://github.com/GeiserX/CashPilot/issues).

## Проєкти, які порівнюються { #projects-compared }

| Проєкт | Що ми перевірили | Зірки на 2026-12-09 | Ліцензія |
|---|---|---|---|
| [money4band][m4b-tree] | Випуск 5.0.0, коміт тегу `af9d903` (2026-07-25) | 476 | GPL-3.0 |
| [income-generator][igm-tree] (IGM) | Випуск 3.0.0-beta.10, коміт тегу `79f0193` (2026-12-04), а також твердження README про його закритий бінарний файл | 245 | Пропрієтарна, [власна ліцензія v1.4][igm-license] |
| [InternetIncome][ii-tree] | `main` на `91c3389` (2026-12-07) | 259 | Файлу LICENSE немає. [README][ii-license] дозволяє копіювати оригінал і забороняє поширювати змінені копії |
| [CashFactory][cf-tree] | `main` на `0ff4bd0` (2025-04-08) | 410 | Файл [LICENSE][cf-license-file] — GPL-3.0, але [README][cf-license] забороняє поширювати змінені копії |
| [home-assistant-passive-income][ha-tree] (доповнення HA) | Випуск 2.0.6, `bf4b9f4` (2026-11-03) | 106 | Unlicense |
| CashPilotClub | Поточний каталог у `main`: числа в його стовпці генеруються, тож змінюються з кожною зміною каталогу | 91 | GPL-3.0 |

Коли ми перевіряли, money4band мав дві лінії коду. Його типова гілка `main` (`3bfafb1`) містила код 4.x, а випуск 5.0.0 було зібрано з окремої історії. Відтоді `main` перейшла на 5.x. Вона на `de001e9` (2026-11-23), через три коміти після випуску 5.1.2. Ця сторінка порівнює випуск 5.0.0.

Вебінтерфейс IGM, керування парком і бінарний інсталятор мають закритий код і відсутні в його репозиторії. Там, де клітинка залежить від них, вона каже «твердження README» і посилається на рядок README. Усе інше в стовпці IGM взято зі скриптів оболонки та файлів compose у репозиторії.

Не включено: [earning-machine](https://github.com/jf-m/earning-machine) і [passiveMachine](https://github.com/Xpl0itU/passiveMachine) не мали комітів з 2024 року. Пошук на GitHub не знайшов нічого іншого, що підтримується і запускає більше одного застосунку, лише образи для одного застосунку.

## Коротко { #short-version }

- **InternetIncome, money4band, IGM і, починаючи з v1.69.0, CashPilotClub можуть заробляти на багатьох IP через проксі.** Перші три запускають кожен застосунок по разу на кожен проксі, і проксі — головна функція InternetIncome. CashPilotClub запускає додаткові копії сервісу, уже розгорнутого на воркері, кожну через проксі SOCKS5, HTTP CONNECT або exit node Tailscale ([копії через проксі](proxies.md)).
- **InternetIncome запускає 25 застосунків, IGM 20, а воркер CashPilotClub <!-- n:docker -->31<!-- /n -->.** Загалом CashPilotClub відстежує більше сервісів (<!-- n:live -->63<!-- /n -->), бо він також стежить за сервісами у вигляді розширень браузера, десктопних застосунків і GPU, яких він не запускає. Починаючи з v1.64.0 він також може запускати будь-який образ, який ви вкажете, як [власний сервіс](custom-services.md).
- **money4band і IGM отримують щоденні винагороди за вас, а CashPilotClub — ні.** money4band і IGM підтримують образи застосунків актуальними за допомогою Watchtower. У money4band Watchtower тримає сокет Docker. В IGM він працює через проксі сокета, щойно IGM Guard його перемкне, і тримає сокет, коли Guard вимкнено. Починаючи з v3.2.1 CashPilotClub має власну щоденну перевірку через свій проксі сокета. Нові інсталяції оновлюються самі, а оновлені інсталяції починають із вимкненою перевіркою. Вона пропускає образи, закріплені за дайджестом. Коли нова збірка дає збій, вона знову запускає старий контейнер і повідомляє вам, якщо й це не вдається.
- **CashPilotClub — єдиний тут, хто читає баланси з ваших акаунтів у провайдерів і зберігає історію.** money4band 5.0.0 показує оцінки з власного каталогу, а не з ваших акаунтів. Інші посилаються на панель кожного провайдера.
- **CashPilotClub — єдиний тут проєкт із відкритим кодом з одним UI для багатьох серверів.** README IGM заявляє про керування парком, але цей код у його закритому бінарному файлі.
- **CashPilotClub (починаючи з v1.70.0) та IGM (починаючи з 3.0.0-beta.10, 2026-12-04) типово не пускають контейнери застосунків для заробітку у вашу LAN, з обмеженнями.** В IGM це типово діє для нових інсталяцій та інсталяцій, де ще немає жодного застосунку IGM. Інсталяція, на якій уже працюють застосунки IGM, лишається без ізоляції, доки ви не ввімкнете IGM Guard ([примітки до випуску][igm-release], [код][igm-guard-mode]). У CashPilotClub ізоляцію ввімкнено для нових інсталяцій і для оновлених інсталяцій, у яких немає застосунків для заробітку на типовому bridge Docker. Оновлена інсталяція, чиї застосунки для заробітку вже на цьому bridge, залишає їх там, доки ви не ввімкнете ізоляцію, а мережа, яку ви вкажете в `CASHPILOT_CONTAINER_NETWORK`, не отримує бар'єра від CashPilotClub ([ізоляція](isolation.md#modes)). Починаючи з 2.0.7 Mysterium теж працює за бар'єром; вузол, розгорнутий до 2.0.6 включно, залишається в мережі хоста, без бар'єра, доки ви його не перерозгорнете ([Mysterium за бар'єром](mysterium-fence.md)).
- **Усі інші проєкти тут досі запускають IPRoyal Pawns, який припинив спільне використання трафіку у 2026 році ([Pawns][pawns-end]).** IGM досі пропонує 5 недіючих провайдерів, InternetIncome — 4, money4band 5.0.0 — 3 (1 у 5.1.2), CashFactory — 2, а доповнення HA — 1 ([рядок нижче](#side-by-side)). CashPilotClub веде каталог, який підтримується: він приховує кожного провайдера, якого позначає як недіючого, і відмовляється його розгортати. Сторінка [Припинені сервіси](discontinued-services.md) наводить причину для більшості з них. Щотижнева перевірка шукає посилання провайдерів, які перестали працювати ([workflow][cp-liveness]).

## Поруч { #side-by-side }

Стовпець CashPilotClub описує поточний каталог у `main`, а не випуск: його числа генеруються з каталогу, тож між випусками вони можуть описувати ще не випущений код. Кожна його клітинка коротка, а подробиці й посилання на код зібрано в [примітках під таблицею](#cashpilot-notes). Інші стовпці описують коміти з таблиці вище.

| | CashPilotClub | money4band 5.0.0 | IGM | InternetIncome | CashFactory | Доповнення HA |
|---|---|---|---|---|---|---|
| Застосунки, які він може запускати (див. [як ми рахували](#how-we-counted)) | <!-- n:docker -->31<!-- /n --> запускає воркер, плюс [власні образи](custom-services.md); <!-- n:live -->63<!-- /n --> відстежується загалом | 15 ([каталог][m4b-catalog]). README каже 35, що [включає][m4b-readme-35] застосунки спільноти та покинуті | 20 ([apps.json][igm-apps]) | 25 ([скрипт][ii-script]) | 11 ([файл compose][cf-compose]) | 10 ([теки доповнень][ha-tree]) |
| Недіючі провайдери, яких він досі запускає (див. [як ми рахували](#how-we-counted)) | Немає. Провайдер, позначений як недіючий, зламаний або покинутий, прихований, і його розгортання відхиляється ([код][cp-undeployable]) | 3 з 15: IPRoyal Pawns, BearShare і PacketShare ([каталог][m4b-catalog]). Випуск 5.1.2 прибрав BearShare і PacketShare, але досі запускає Pawns ([5.1.2][m4b-512-pawns]) | 5 з 20 в `apps.json`: Pawns, Peer2Profit, SpeedShare, GagaNode і WizardGain ([apps][igm-apps]). Його файли compose також досі визначають BearShare і PacketShare, разом 7 ([compose][igm-bearshare], [compose][igm-packetshare]) | 4 з 25: Pawns, PacketShare, Peer2Profit і WizardGain ([скрипт][ii-pawns], [2][ii-packetshare], [3][ii-p2p], [4][ii-wizardgain]). Його блок Depin також входить у Gradient, винагороди за вузли якого припинилися в серпні 2025 року ([скрипт][ii-depin]) | 2 з 11: Pawns і Peer2Profit ([compose][cf-dead]) | 1 з 10: Pawns ([доповнення][ha-pawns]) |
| Як його встановити | Docker Compose: один UI плюс воркер на кожному сервері ([парк](fleet.md)) | Python CLI або готовий бінарний файл, що записує файл compose ([випуск][m4b-tree]) | Інсталятор `curl \| sh` ([README][igm-install]), який завантажує закритий бінарний файл, що перевіряється лише за файлом SHA256SUMS з того самого випуску ([інсталятор][igm-installer-sums]) | Один bash-скрипт на 1 788 рядків, що викликає `sudo docker run` ([скрипт][ii-script]) | Статичний файл compose плюс `setup.sh`, що запускається через sudo ([налаштування][cf-setup]) | Репозиторій доповнень Home Assistant; потребує Home Assistant OS або Supervised |
| Багато серверів, один вигляд | Так ([парк](fleet.md)) | Ні, один стек на пристрій | README заявляє, що так, у закритому бінарному файлі ([README][igm-features]) | Ні | Ні | Ні |
| Багато проксі чи IP | Так, через проксі SOCKS5, HTTP CONNECT або exit node Tailscale ([копії через проксі](proxies.md), [примітки](#cashpilot-notes)) | Так ([README][m4b-features], [код][m4b-multiproxy]) | Так ([README][igm-features], [compose][igm-proxy]) | Так, його головна функція ([README][ii-readme-top]) | Ні | Ні |
| Заробіток | <!-- n:collectors -->21<!-- /n --> збирач читає баланси з ваших акаунтів у провайдерів і зберігає історію | Оцінки з діапазонів каталогу, а не дані акаунта ([код][m4b-earnings]) | У скриптах не знайдено | Немає | Немає | Немає |
| Виплати | Пропонує виплату, коли баланс падає, і записує її, щойно ви підтвердите ([схема][cp-payouts]) | Немає | Немає | Немає | Немає | Немає |
| Отримання щоденних винагород | Ні | Так, sidecar-контейнери ([README][m4b-features]) | Так ([README][igm-features], [compose][igm-sidecars]) | Ні | Ні | Ні |
| Облікові дані на диску | Зашифровані (Fernet) у базі даних UI. Починаючи з v3.1.0 ключ може зберігатися поза текою даних, як секрет Docker або з менеджера секретів ([примітки](#cashpilot-notes)) | Зашифровані (Fernet); файл ключа лежить у каталозі даних ([код][m4b-crypto]) | Зашифровані (AES-256 за допомогою openssl); файл ключа лежить поруч зі сховищем ([код][igm-encryptor]) | Відкритим текстом у `properties.conf`; деякі паролі передаються як аргументи `docker run` ([скрипт][ii-password-arg]) | Відкритим текстом у `.env` ([файл][cf-env]) | Параметри доповнення, які Supervisor зберігає в `/data/options.json` ([документація HA][ha-options]) |
| Параметри контейнерів застосунків для заробітку | Можливості вимкнено, крім тих, що надає каталог; `no-new-privileges`, ліміт pids; привілейований режим відхиляється ([примітки](#cashpilot-notes)) | `no-new-privileges` на кожному непривілейованому сервісі ([код][m4b-nnp]); контейнер проксі привілейований з `NET_ADMIN` ([шаблон][m4b-tun]) | Для сервісів застосунків нічого не задано; Mysterium отримує `NET_ADMIN` ([compose][igm-hosting-myst]); контейнер проксі отримує `NET_ADMIN`, з `no-new-privileges` і лімітом pids ([compose][igm-proxy]) | Ebesucher працює з `seccomp=unconfined` ([скрипт][ii-seccomp]); контейнери проксі та Mysterium отримують `NET_ADMIN` | Нічого не задано | Жодне доповнення не просить привілейованого режиму, мережі хоста чи доступу до Docker API ([приклад конфігурації][ha-config]) |
| Куди монтується сокет Docker | У проксі сокета, який фільтрує кожен виклик, і в одноразовий контейнер, коли ви переносите старішу інсталяцію ([примітки](#cashpilot-notes)) | Watchtower ([шаблон][m4b-watchtower]) | З увімкненим IGM Guard, що типово для нових інсталяцій: проксі сокета (sockguard) у внутрішній мережі, до якого звертається Watchtower ([compose][igm-sockguard]). Якщо це перемикання не вдається, IGM про це повідомляє, і Watchtower лишається із сирим сокетом ([код][igm-guard-switch]). З вимкненим Guard: Watchtower, із сирим сокетом ([compose][igm-watchtower-raw]). Коренева файлова система Watchtower лише для читання, і він задає `no-new-privileges` ([compose][igm-watchtower]) | Чотири допоміжні контейнери для перезапуску ([скрипт][ii-sock-helper]) і Watchtower ([скрипт][ii-watchtower]) | Portainer, опублікований на портах 8000, 9000 і 9443 на всіх інтерфейсах ([compose][cf-portainer]), і два Watchtower ([compose][cf-watchtower-ps], [compose][cf-watchtower-efm]) | Немає |
| Теги образів | Кожен образ застосунку для заробітку з каталогу, який воркер може розгорнути (<!-- n:digest_pinned -->31<!-- /n --> з <!-- n:docker -->31<!-- /n -->), закріплено за дайджестом, що перевіряє тест ([тест][cp-pin-test]). [Власний сервіс](custom-services.md) може використовувати тег без дайджесту | Усі 15 образів застосунків використовують `:latest` ([приклад][m4b-image]); контейнер проксі закріплено на v2.6.0, Watchtower — на `:1` | Здебільшого без тегу, тож Docker використовує `latest` ([compose][igm-hosting]). Кілька застосунків отримують тег з `apps.json`, як-от `:alpine` для EarnApp на кожній платформі та теги ARM для Traffmonetizer ([apps][igm-apps]) | Здебільшого `:latest` ([приклад][ii-seccomp]); EarnApp `:lite`, Honeygain закріплено на 0.6.6 під час роботи через проксі на amd64 ([скрипт][ii-honeygain]), Traffmonetizer — теги для кожної архітектури на ARM; Watchtower `:nightly` | `:latest` або без тегу, крім EarnApp `:lite` ([compose][cf-compose]) | Одна версія на доповнення, яку піднімає щоденне завдання CI ([workflow][ha-bump], [приклад][ha-dockerfile]) |
| Оновлення образів застосунків | Починаючи з v3.2.1 — щоденна перевірка, яку ви налаштовуєте для парку, машини чи застосунку: вимкнено, лише сповіщати або оновлювати автоматично. Нові інсталяції починають з «оновлювати автоматично», оновлені — з «вимкнено». Образи, закріплені за дайджестом, пропускаються. Новий контейнер, який дає збій протягом 2 хвилин, замінюється старим, і вам повідомляють, якщо старий не запускається ([оновлення образів](image-updates.md), [код][cp-image-updates]) | Watchtower ([шаблон][m4b-watchtower]) | Watchtower кожні 4 години ([compose][igm-watchtower]) | Watchtower раз на день, якщо ви його ввімкнете ([скрипт][ii-watchtower]) | Два Watchtower, кожен обмежений одним застосунком, PacketStream ([compose][cf-watchtower-ps]) і EarnFM ([compose][cf-watchtower-efm]); інші 9 застосунків не оновлюються | Оновлення доповнень Home Assistant |
| Ізоляція LAN | Типово ввімкнена для нових інсталяцій Docker, але не на Podman ([ізоляція](isolation.md#lan-isolation-by-default), [примітки](#cashpilot-notes)) | Власна підмережа bridge ([конфігурація][m4b-subnet]), яка не блокує LAN | IGM Guard, типово ввімкнений для нових інсталяцій починаючи з 3.0.0-beta.10. Таблиця брандмауера відкидає приватні діапазони, діапазон tailnet, link-local метадані та трафік до хоста ([код][igm-guard]). На інсталяції, де вже працюють застосунки IGM, він лишається вимкненим, доки ви його не ввімкнете ([код][igm-guard-mode], [примітки до випуску][igm-release]) | Не знайдено | Не знайдено | Не знайдено |
| ARM | UI і воркер для arm64, з перевіркою платформи перед кожним розгортанням ([ARM](arm.md)) | Бінарні файли для arm64 і armv7 ([випуск][m4b-release]) | README заявляє amd64 і arm64, arm32 з обмеженнями, і налаштовує QEMU ([README][igm-arch]) | Потребує емуляції binfmt для образів лише під amd64 ([README][ii-arm]) | README каже, що на Raspberry Pi не працює ([README][cf-raspberry]) | Залежно від доповнення; ProxyRack лише для amd64 ([конфігурація][ha-proxyrack]) |
| UI | Вебінтерфейс, а також клієнти Desktop, Android, MCP і Home Assistant | CLI, меню і локальна вебпанель, типово прив'язана до 127.0.0.1 ([код][m4b-bind]) | CLI, меню і, за README, вебінтерфейс на порту 4747, доступний у LAN ([README][igm-webui]) | Немає, це скрипт | Сторінка закладок на порту 80 плюс Portainer ([README][cf-ui]) | Панель доповнення Home Assistant |
| Найновіший випуск | v3.6.0, 2026-12-08 | 5.1.2, 2026-11-20. Ця сторінка порівнює 5.0.0 | 3.0.0-beta.10, 2026-12-04 | Версійних випусків немає | v1.10, 2024-07-17 | 2.0.10, 2026-11-17. Ця сторінка порівнює 2.0.6 |
| Вихідні виклики, крім застосунків | Перевірка оновлень, визначення публічної IP, курси обміну й ончейн-баланси ([примітки](#cashpilot-notes)) | Випуски GitHub для перевірки оновлень ([код][m4b-updater]); Docker Hub і ghcr.io для перевірки тегів образів ([код][m4b-registry]); коли ви запускаєте перевірку IP, `api.ipify.org`, `ifconfig.me` або `icanhazip.com` для вашої публічної IP і `ip-api.com` через звичайний HTTP для оцінок IP ([код][m4b-ipscore]) | Випуски GitHub ([код][igm-version]); `api.ipify.org`, `ifconfig.me` або `icanhazip.com` для вашої публічної IP ([код][igm-ifconfig]); `ip-api.com` через звичайний HTTP для оцінок IP ([код][igm-ipscore]). Закритий бінарний файл не перевірявся | Не знайдено | Не знайдено | Не знайдено |

### Примітки до стовпця CashPilotClub { #cashpilot-notes }

- **Багато проксі чи IP.** Починаючи з v1.69.0 CashPilotClub запускає додаткові копії сервісу, уже розгорнутого на воркері, кожну через власний проксі. SOCKS5 і HTTP CONNECT передають лише TCP: тунель випускає лише TCP на порт проксі, тож UDP-релеї SOCKS5 відкидаються. Exit node Tailscale передає і UDP. Застосунок для заробітку ділить простір імен мережі з контейнером тунелю ([код][cp-proxy-deploy]). Цей простір імен випускає лише loopback, тунель і власне з'єднання тунелю з проксі: TCP на його адресу й порт або позначені пакети tailscaled ([брандмауер тунелю][cp-tunnel-fw]). Починаючи з v3.2.1 копія, яка має `NET_ADMIN`, `NET_RAW` або `/dev/net/tun`, отримує власний простір імен у внутрішній мережі, єдиний вихід з якої — шлюз. Шлюз застосовує ці правила у власному просторі імен, поза досяжністю копії ([ізольовані тунелі](proxies.md#copies-that-need-net_admin-or-net_raw)). Тож мертвий проксі зупиняє застосунок для заробітку замість витоку його трафіку ([як це працює](proxies.md#how-it-works)). Сервіс не може працювати через проксі, якщо йому потрібні мережа хоста, опубліковані порти, GPU, пристрій хоста, відмінний від `/dev/net/tun`, або `SYS_ADMIN`, або якщо його умови забороняють проксі чи контейнери. Копія також не може ділити теку хоста з оригіналом. Починаючи з v3.2.1 `NET_ADMIN`, `NET_RAW` і `/dev/net/tun` працюють після того, як власник позначить кожен із них; раніше кожен відхилявся. Сервіс, умови якого дозволяють призупинити акаунт (Honeygain), раніше працював, а тепер теж потребує позначки. Тож починаючи з v3.2.1 <!-- n:noproxy -->15<!-- /n --> з <!-- n:docker -->31<!-- /n --> застосунків для заробітку заробляють лише з власної IP сервера ([що не може](proxies.md#what-cannot-run-through-a-proxy)).
- **Заробіток.** Деяким збирачам потрібні cookie або токен, скопійовані з вашого браузера, і частина з них спливає. Посібник кожного сервісу каже, яким саме.
- **Облікові дані на диску.** Типово UI зберігає файл ключа шифрування в тому самому томі даних, що й базу даних ([код][cp-fernet]). Починаючи з v3.1.0 `CASHPILOT_ENCRYPTION_KEY_FILE` виносить ключ за межі цього тому, наприклад у секрет Docker або менеджер секретів. Тоді UI відмовляється запускатися з ключем, який не розшифровує жодного зі збережених облікових даних ([посібник](encryption-key.md)). Облікові дані застосунків для заробітку надходять на кожен воркер як змінні середовища контейнера, тож типово в конфігурації Docker цього воркера вони у відкритому вигляді (`docker inspect`). Починаючи з v3.1.0, з `CASHPILOT_EARNER_SECRETS=file`, воркер тримає паролі більшості застосунків для заробітку з каталогу поза цією конфігурацією ([посібник](earner-secrets.md)).
- **Параметри контейнерів застосунків для заробітку.** Воркер вимикає всі можливості, а потім повертає ті, які каталог указує для сервісу. Він задає `no-new-privileges` і ліміт pids та відхиляє привілейовані контейнери ([код][cp-hardening], [код][cp-privileged], [типові налаштування безпеки](security-defaults.md)). Mysterium працює у власному просторі імен мережі на bridge за бар'єром з `NET_ADMIN`, `SETUID` і `SETGID`, на образі, закріпленому за дайджестом ([каталог][cp-myst]). Необов'язкове середовище виконання gVisor може додати ядро в просторі користувача ([середовища виконання](security-defaults.md#container-runtimes-gvisor-where-it-works)).
- **Сокет Docker.** Починаючи з v1.71.0 у воркера немає сокета. Його тримає проксі сокета: `drumsergio/cashpilot-socket-proxy` з політикою sockguard, вбудованою в образ ([compose][cp-sock]). Захист забезпечує саме його фільтрація. Його монтування `:ro` — ні, бо прив'язка Unix-сокета лише для читання все одно дає повний Docker API. Воркер отримує відфільтровану копію, яка відхиляє привілейовані контейнери, прив'язки `/` чи сокета, а також можливості й пристрої поза тими, що в каталозі ([проксі сокета](security-defaults.md#docker-socket-proxy)). Застосунок для заробітку ніколи не отримує сокет ([код][cp-mounts]). Починаючи з sockguard 2.4.10 проксі прив'язує шлях хоста зі списку лише як сам цей шлях, тож символічне посилання, підкинуте в дозволену теку, нікуди не веде, а починаючи з v4.0.2 `cashpilot-socket-proxy` під час запуску відхиляє вкладені шляхи в `CASHPILOT_PROXY_BIND_MOUNTS` і `CASHPILOT_COMPOSE_DIR` ([подробиці](security-defaults.md#docker-socket-proxy)). Лістинги TrueNAS і Cosmos, а також воркер Unraid, встановлений до шаблону з проксі, досі монтують у воркер сирий сокет ([магазини застосунків](app-stores.md)).
- **Ізоляція LAN.** Типово ввімкнена починаючи з v1.70.0, для нових інсталяцій і для оновлених інсталяцій, у яких немає застосунків для заробітку на типовому bridge Docker. Воркер розміщує застосунки для заробітку на власному bridge і записує для нього таблицю брандмауера ([код][cp-fence]). Таблиця відкидає приватні діапазони, діапазон tailnet, хмарні метадані, під'єднані підмережі хоста і сам хост. Якщо ввімкнено визначення публічної IP, вона також відкидає публічну IP дому ([ізоляція](isolation.md#lan-isolation-by-default)). Оновлена інсталяція, чиї застосунки для заробітку вже на типовому bridge, залишається там, доки ви не натиснете **Turn on isolation** (Увімкнути ізоляцію). `CASHPILOT_ISOLATION=off` вимикає її. Якщо задано `CASHPILOT_CONTAINER_NETWORK`, CashPilotClub не записує бар'єра для цієї мережі, і правила брандмауера — ваша справа. У Podman бар'єра немає, і сторінка парку про це повідомляє ([режими](isolation.md#modes), [код][cp-fence-mode]). Починаючи з 2.0.7 Mysterium теж за бар'єром. Вузол, розгорнутий до 2.0.6 включно, залишається в мережі хоста, доки ви його не перерозгорнете ([Mysterium за бар'єром](mysterium-fence.md)). Перевірка показує, до чого мають доступ застосунки для заробітку ([перевірка](isolation-check.md)).
- **Вихідні виклики.** Окрім самих застосунків, CashPilotClub звертається до:
    - випусків GitHub раз на день, щоб перевірити оновлення (`CASHPILOT_UPDATE_CHECK=off` це вимикає, [код][cp-update]).
    - `api.ipify.org`, `ifconfig.me` або `icanhazip.com` раз на годину з кожного воркера, щоб дізнатися його публічну IP (`CASHPILOT_EGRESS_DETECT=off` це вимикає, [код][cp-egress]).
    - CoinGecko і Frankfurter для курсів обміну ([код][cp-rates]).
    - mempool.space, api.kaspa.org і публічних вузлів RPC Ethereum, Ethereum Classic, Polygon і Solana для [ончейн-балансів](onchain.md).
    - iptoasn.com по таблицю назв мереж CashPilotClub, не частіше ніж раз на тиждень, поки на воркері ввімкнено [активність](activity.md#network-names-and-countries) або перевірки IP не вимкнено ([код][cp-ipgeo]).
    - GitHub (raw.githubusercontent.com), check.torproject.org і spamhaus.org по списки для [якості IP](ip-quality.md), не частіше ніж раз на день (список Tor — кожні 6 годин). Жодна зовнішня адреса не надсилається. Settings → IP checks → Off (Налаштування → Перевірки IP → Вимкнено) це вимикає.
    - proxycheck.io, api.ipapi.is і api.abuseipdb.com, лише коли власник перемикає перевірки IP на онлайн. Кожен отримує зовнішню адресу, яку перевіряє ([якість IP](ip-quality.md#the-online-services)).
    - кожного провайдера — для збирачів.

    Панель сама віддає свої шрифти й Chart.js, тож перегляд сторінки не звертається до жодного CDN.

У коді, який ми прочитали, жоден із проєктів не надсилає телеметрію використання. Закритий бінарний файл IGM прочитати не вдалося.

Кожен проєкт тут передає облікові дані застосунків у контейнери як змінні середовища, а InternetIncome частину з них передає ще й як аргументи команд, тож на хості, де працюють застосунки, вони у відкритому вигляді в конфігурації контейнера Docker (`Env` і `Args` у `docker inspect`), і їх може прочитати будь-хто з доступом до Docker. Починаючи з v3.1.0 CashPilotClub може за бажанням тримати паролі більшості застосунків для заробітку з каталогу поза цією конфігурацією (див. примітки до стовпця CashPilotClub). Рядок «Облікові дані на диску» описує лише збережену копію.

## Як ми рахували { #how-we-counted }

- **CashPilotClub.** Сервіси в каталозі зі статусом active або beta і з образом Docker, без урахування обчислень на GPU і майнінгових пулів. Число на цій сторінці береться з `cashpilot-tools-catalog generate-readme-tables`, і CI падає, якщо воно розходиться.
- **money4band 5.0.0.** Один файл JSON на застосунок у `config/catalog/supported/`: 15. «35 apps» у README також враховує каталог спільноти, який типово вимкнено ([конфігурація][m4b-community]), застосунки без образу Docker і покинуті застосунки.
- **IGM.** Записи в `apps.json`: 20, усі ввімкнені. Контейнер проксі, Watchtower і sidecar-контейнери для отримання винагород не враховано.
- **InternetIncome.** Кожен блок коментаря `# Starting ... container` в `internetIncome.sh`, крім блоків проксі та Watchtower: 26. Блоки Chrome і Firefox для Ebesucher — це один застосунок, так само EarnFM і EarnFM Fleetshare, які використовують той самий акаунт EarnFM. Блок розширень Depin запускає Grass і Gradient ([скрипт][ii-depin]), два застосунки. Разом 25. Таблиця в README перелічує 30 застосунків, деякі лише з посиланням для реєстрації.
- **CashFactory.** Сервіси для заробітку в `docker-compose.yml`: 11. Portainer, вебсервер і два Watchtower не враховано. Один сервіс закоментовано.
- **Доповнення HA.** Теки доповнень із файлом конфігурації: 10. Дев'ять використовують `config.yaml`, а EarnFM — `config.yml` ([EarnFM][ha-earnfm]).
- **Недіючі провайдери.** Провайдер вважається недіючим, коли наша сторінка [припинених сервісів](discontinued-services.md) указує його як недіючого. Pawns теж враховано: його власна сторінка каже, що він більше не пропонує спільного використання трафіку ([Pawns][pawns-end]). Ми перевірили кожен список 2026-12-09.

Ми не перевіряли, чи кожен застосунок у кожному списку досі виплачує гроші.

[m4b-tree]: https://github.com/MRColorR/money4band/tree/af9d903e1908f5e7fc205ab6871bad2e0ca51f28
[m4b-release]: https://github.com/MRColorR/money4band/releases/tag/5.0.0
[m4b-catalog]: https://github.com/MRColorR/money4band/tree/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/catalog/supported
[m4b-readme-35]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/README.md?plain=1#L114-L116
[m4b-features]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/README.md?plain=1#L98-L102
[m4b-multiproxy]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/network/multiproxy.py
[m4b-earnings]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/apps/earnings.py#L36-L48
[m4b-crypto]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/core/crypto.py#L20-L22
[m4b-nnp]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/docker/compose_builder.py#L459-L462
[m4b-tun]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/template/user-config.json#L54-L67
[m4b-watchtower]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/template/user-config.json#L78-L97
[m4b-image]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/catalog/supported/HONEYGAIN.json
[m4b-subnet]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/m4b-config.json#L362
[m4b-community]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/m4b-config.json#L375-L381
[m4b-bind]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/api/server.py#L613-L624
[m4b-updater]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/updater.py#L165-L168
[m4b-registry]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/docker/checker.py#L15-L16
[m4b-ipscore]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/network/ip_scorer.py#L24-L30
[m4b-512-pawns]: https://github.com/MRColorR/money4band/blob/eebbdd410131e4b0fd4c9f9d49f84dc60e6a0e3d/config/catalog/supported/IPROYALPAWNS.json

[igm-tree]: https://github.com/XternA/income-generator/tree/79f019398b3c5aceecd9a4c00431a21986f7a7e5
[igm-license]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/LICENSE
[igm-apps]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/apps.json
[igm-features]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L28-L37
[igm-install]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L49
[igm-webui]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L79
[igm-arch]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L126-L132
[igm-installer-sums]: https://github.com/XternA/income-generator/blob/662225aa9ca009a991d1c6247a369ef20adc6850/install.sh#L291-L302
[igm-proxy]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.proxy.yml#L1-L48
[igm-sidecars]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.service.yml
[igm-hosting]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.hosting.yml
[igm-hosting-myst]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.hosting.yml#L105-L116
[igm-watchtower]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.yml#L1-L40
[igm-encryptor]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/encryptor.sh#L15-L22
[igm-version]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/core/version.sh#L8
[igm-ifconfig]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/core/network.sh#L8-L15
[igm-release]: https://github.com/XternA/income-generator/releases/tag/3.0.0-beta.10
[igm-sockguard]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.yml#L41-L73
[igm-watchtower-raw]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.watchtower-raw.yml
[igm-guard]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L149-L185
[igm-guard-mode]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L289-L307
[igm-guard-switch]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L404-L410
[igm-bearshare]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.hosting.yml#L186-L198
[igm-packetshare]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.single.yml#L57-L70
[igm-ipscore]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/ip/ip-score.sh#L94-L97

[ii-tree]: https://github.com/engageub/InternetIncome/tree/91c33890e8c93899e16f9e6bf82e75d9ff42a89b
[ii-license]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/README.md?plain=1#L142-L145
[ii-readme-top]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/README.md?plain=1#L1-L6
[ii-arm]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/README.md?plain=1#L81-L85
[ii-script]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh
[ii-sock-helper]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L538
[ii-seccomp]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L562
[ii-password-arg]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1056
[ii-depin]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1068-L1080
[ii-pawns]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1007-L1025
[ii-packetshare]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1049-L1067
[ii-p2p]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1120-L1138
[ii-wizardgain]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1194-L1212
[ii-honeygain]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1095-L1100
[ii-watchtower]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1439-L1445

[cf-tree]: https://github.com/OlivierGaland/CashFactory/tree/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94
[cf-license-file]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/LICENSE
[cf-license]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/README.md?plain=1#L50-L53
[cf-raspberry]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/README.md?plain=1#L61
[cf-ui]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/README.md?plain=1#L46-L47
[cf-compose]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml
[cf-portainer]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L28-L36
[cf-watchtower-ps]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L131-L145
[cf-watchtower-efm]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L254-L268
[cf-env]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/.env#L25-L26
[cf-dead]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L83-L115
[cf-setup]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/setup.sh#L12

[ha-tree]: https://github.com/bvlinsky/home-assistant-passive-income/tree/bf4b9f4558a06fef28154cde51d2aff087713b0e
[ha-config]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/honeygain/config.yaml
[ha-proxyrack]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/proxyrack/config.yaml
[ha-dockerfile]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/honeygain/Dockerfile#L1
[ha-bump]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/.github/workflows/update-addon-versions.yml#L5
[ha-pawns]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/pawns/config.yaml
[ha-earnfm]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/earnfm/config.yml
[ha-options]: https://developers.home-assistant.io/docs/add-ons/configuration#options--schema

[cp-payouts]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/database.py#L541-L557
[cp-fernet]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/database.py#L51
[cp-hardening]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/orchestrator.py#L1534-L1541
[cp-privileged]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L1977-L1978
[cp-mounts]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L1586-L1631
[cp-myst]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/services/bandwidth/mysterium.yml#L25-L27
[cp-pin-test]: https://github.com/GeiserX/CashPilot/blob/02664c39a36d04c1555bfda169f478323d6d48e3/tests/test_catalog_image_pins.py#L16-L46
[cp-sock]: https://github.com/GeiserX/CashPilot/blob/4e205e8f02b812ee9dc2d72e4b3f5622f2d4322b/docker-compose.yml#L146-L205
[cp-update]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/update_check.py#L46-L56
[cp-rates]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/exchange_rates.py#L125-L145
[cp-egress]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L373-L380
[cp-proxy-deploy]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/proxy_tunnel.py#L1145
[cp-tunnel-fw]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/tunnel/cp-tunnel#L1-L27
[cp-fence]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/lan_fence.py#L103-L125
[cp-fence-mode]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/lan_fence.py#L29-L52
[cp-ipgeo]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/ipgeo.py#L1-L40
[cp-image-updates]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/image_updates.py#L19-L30
[cp-undeployable]: https://github.com/GeiserX/CashPilot/blob/b9ea4df631f0aa270acd1640784cc184e7370254/app/constants.py#L50-L54
[cp-liveness]: https://github.com/GeiserX/CashPilot/blob/b9ea4df631f0aa270acd1640784cc184e7370254/.github/workflows/catalog-liveness.yml#L1-L10

[pawns-end]: https://pawns.app/llm-info/
