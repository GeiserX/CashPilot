---
source_hash: db2bae11fa9c
---
# Сравнение CashPilotClub с другими проектами { #how-cashpilot-compares }

На этой странице CashPilotClub сравнивается с другими открытыми проектами, которые запускают несколько приложений пассивного дохода в Docker. Мы проверили каждый проект 2026-12-09: его последний коммит и выпуск, его звёзды и неработающих провайдеров, которых он всё ещё запускает. В тот же день мы заново прочитали и каждую ячейку IGM и CashFactory. Столбцы money4band и дополнений HA описывают указанные ниже выпуски, которые мы читали 2026-11-04. Столбец CashPilotClub мы читали 2026-11-28, а столбец InternetIncome — 2026-12-09. Каждая ячейка о другом проекте ссылается на файл, из которого она взята, на фиксированном коммите, чтобы вы могли проверить сами. Если ячейка неверна или устарела, пожалуйста, [откройте issue](https://github.com/GeiserX/CashPilot/issues).

## Сравниваемые проекты { #projects-compared }

| Проект | Что мы проверили | Звёзды на 2026-12-09 | Лицензия |
|---|---|---|---|
| [money4band][m4b-tree] | Выпуск 5.0.0, коммит тега `af9d903` (2026-07-25) | 476 | GPL-3.0 |
| [income-generator][igm-tree] (IGM) | Выпуск 3.0.0-beta.10, коммит тега `79f0193` (2026-12-04), плюс утверждения README о его закрытом бинарнике | 245 | Проприетарная, [собственная лицензия v1.4][igm-license] |
| [InternetIncome][ii-tree] | `main` на `91c3389` (2026-12-07) | 259 | Файла LICENSE нет. [README][ii-license] разрешает копировать оригинал и запрещает распространять изменённые копии |
| [CashFactory][cf-tree] | `main` на `0ff4bd0` (2025-04-08) | 410 | Файл [LICENSE][cf-license-file] — GPL-3.0, но [README][cf-license] запрещает распространять изменённые копии |
| [home-assistant-passive-income][ha-tree] (дополнения HA) | Выпуск 2.0.6, `bf4b9f4` (2026-11-03) | 106 | Unlicense |
| CashPilotClub | Текущий каталог в `main`: числа в его столбце генерируются, поэтому меняются с каждым изменением каталога | 91 | GPL-3.0 |

На момент нашей проверки у money4band было две линии кода. Его ветка по умолчанию `main` (`3bfafb1`) содержала код 4.x, а выпуск 5.0.0 был собран из отдельной истории. С тех пор `main` перешла на 5.x. Она находится на `de001e9` (2026-11-23), через три коммита после выпуска 5.1.2. На этой странице сравнивается выпуск 5.0.0.

Веб-интерфейс IGM, управление парком и бинарник установщика закрыты и в его репозитории их нет. Где ячейка зависит от них, в ней написано «README утверждает», и она ссылается на строку README. Всё остальное в столбце IGM взято из shell-скриптов и файлов compose в репозитории.

Не включены: в [earning-machine](https://github.com/jf-m/earning-machine) и [passiveMachine](https://github.com/Xpl0itU/passiveMachine) не было коммитов с 2024 года. Поиск по GitHub не нашёл больше ничего поддерживаемого, что запускает больше одного приложения, только образы с одним приложением.

## Коротко { #short-version }

- **InternetIncome, money4band, IGM и, начиная с v1.69.0, CashPilotClub могут зарабатывать на многих IP через прокси.** Первые три запускают каждое приложение по одному разу на прокси, и прокси — главная функция InternetIncome. CashPilotClub запускает дополнительные копии сервиса, уже развёрнутого на воркере, каждую через прокси SOCKS5, HTTP CONNECT или выходной узел Tailscale ([копии через прокси](proxies.md)).
- **InternetIncome запускает 25 приложений, IGM 20, а воркер CashPilotClub <!-- n:docker -->31<!-- /n -->.** Всего CashPilotClub отслеживает больше сервисов (<!-- n:live -->63<!-- /n -->), потому что он следит и за сервисами в виде расширений браузера, десктопных приложений и GPU, которые он не запускает. Начиная с v1.64.0 он также может запускать любой образ, который вы назовёте, как [собственный сервис](custom-services.md).
- **money4band и IGM получают за вас ежедневные награды, а CashPilotClub нет.** money4band и IGM обновляют образы приложений через Watchtower. В money4band Watchtower держит сокет Docker. В IGM он работает через прокси сокета, когда IGM Guard его на это переключил, и держит сокет, когда Guard выключен. Начиная с v3.2.1 у CashPilotClub есть собственная ежедневная проверка, через его прокси сокета. Новые установки обновляются сами, а у обновлённых установок проверка поначалу выключена. Она пропускает образы, закреплённые по digest. Если новая сборка не работает, она снова запускает старый контейнер и сообщает вам, если не удалось и это.
- **CashPilotClub — единственный здесь, кто читает балансы из ваших аккаунтов у провайдеров и хранит историю.** money4band 5.0.0 показывает оценки из собственного каталога, а не из ваших аккаунтов. Остальные дают ссылки на панель каждого провайдера.
- **CashPilotClub — единственный открытый проект здесь с одним интерфейсом для многих серверов.** README IGM утверждает, что у него есть управление парком, но этот код находится в его закрытом бинарнике.
- **CashPilotClub (начиная с v1.70.0) и IGM (начиная с 3.0.0-beta.10, 2026-12-04) по умолчанию не пускают контейнеры приложений для заработка в вашу LAN, с ограничениями.** В IGM это действует по умолчанию для новых установок и установок, где ещё нет ни одного приложения IGM. В установке, где приложения IGM уже работают, защита остаётся выключенной, пока вы не включите IGM Guard ([примечания к выпуску][igm-release], [код][igm-guard-mode]). В CashPilotClub она включена для новых установок и для обновлённых установок без приложений для заработка на мосте Docker по умолчанию. Обновлённая установка, чьи приложения для заработка уже стоят на этом мосте, оставляет их там, пока вы не включите изоляцию, а сеть, которую вы укажете в `CASHPILOT_CONTAINER_NETWORK`, не получает барьера от CashPilotClub ([изоляция](isolation.md#modes)). Начиная с 2.0.7 Mysterium тоже работает за барьером; узел, развёрнутый до 2.0.6 включительно, остаётся в сети хоста, без барьера, пока вы его не переразвернёте ([Mysterium за барьером](mysterium-fence.md)).
- **Все остальные проекты здесь по-прежнему запускают IPRoyal Pawns, который прекратил делиться трафиком в 2026 году ([Pawns][pawns-end]).** IGM всё ещё предлагает 5 неработающих провайдеров, InternetIncome 4, money4band 5.0.0 3 (1 в 5.1.2), CashFactory 2, а дополнения HA 1 ([строка ниже](#side-by-side)). CashPilotClub поддерживает свой каталог в актуальном виде: он скрывает каждого провайдера, которого помечает как неработающего, и отказывается его развёртывать. На странице [закрытых сервисов](discontinued-services.md) указана причина для большинства из них. Еженедельная проверка ищет ссылки провайдеров, которые перестали работать ([workflow][cp-liveness]).

## Рядом { #side-by-side }

Столбец CashPilotClub описывает текущий каталог в `main`, а не выпуск: его числа генерируются из каталога, поэтому между выпусками они могут описывать ещё не выпущенный код. Каждая его ячейка короткая, а подробности и ссылки на код собраны в [примечаниях под таблицей](#cashpilot-notes). Остальные столбцы описывают коммиты из таблицы выше.

| | CashPilotClub | money4band 5.0.0 | IGM | InternetIncome | CashFactory | Дополнения HA |
|---|---|---|---|---|---|---|
| Сколько приложений может запустить (см. [как мы считали](#how-we-counted)) | <!-- n:docker -->31<!-- /n --> запускает воркер, плюс [собственные образы](custom-services.md); всего отслеживается <!-- n:live -->63<!-- /n --> | 15 ([каталог][m4b-catalog]). README говорит о 35, что [включает][m4b-readme-35] приложения сообщества и исключённые | 20 ([apps.json][igm-apps]) | 25 ([скрипт][ii-script]) | 11 ([файл compose][cf-compose]) | 10 ([папки дополнений][ha-tree]) |
| Неработающие провайдеры, которых всё ещё запускает (см. [как мы считали](#how-we-counted)) | Нет. Провайдер, помеченный как неработающий, сломанный или исключённый, скрыт, и его развёртывание отклоняется ([код][cp-undeployable]) | 3 из 15: IPRoyal Pawns, BearShare и PacketShare ([каталог][m4b-catalog]). Выпуск 5.1.2 исключил BearShare и PacketShare и по-прежнему запускает Pawns ([5.1.2][m4b-512-pawns]) | 5 из 20 в `apps.json`: Pawns, Peer2Profit, SpeedShare, GagaNode и WizardGain ([apps][igm-apps]). В его файлах compose также всё ещё определены BearShare и PacketShare, всего 7 ([compose][igm-bearshare], [compose][igm-packetshare]) | 4 из 25: Pawns, PacketShare, Peer2Profit и WizardGain ([скрипт][ii-pawns], [2][ii-packetshare], [3][ii-p2p], [4][ii-wizardgain]). Его блок Depin также входит в Gradient, чьи награды за узлы закончились в августе 2025 года ([скрипт][ii-depin]) | 2 из 11: Pawns и Peer2Profit ([compose][cf-dead]) | 1 из 10: Pawns ([дополнение][ha-pawns]) |
| Как устанавливается | Docker Compose: один UI плюс воркер на каждом сервере ([парк](fleet.md)) | Python CLI или готовый бинарник, который пишет файл compose ([выпуск][m4b-tree]) | Установщик `curl \| sh` ([README][igm-install]), который скачивает закрытый бинарник, проверяемый только по файлу SHA256SUMS из того же выпуска ([установщик][igm-installer-sums]) | Один bash-скрипт на 1 788 строк, который вызывает `sudo docker run` ([скрипт][ii-script]) | Статический файл compose плюс `setup.sh`, запускаемый через sudo ([настройка][cf-setup]) | Репозиторий дополнений Home Assistant; нужен Home Assistant OS или Supervised |
| Много серверов, один вид | Да ([парк](fleet.md)) | Нет, один стек на устройство | README утверждает, что да, в закрытом бинарнике ([README][igm-features]) | Нет | Нет | Нет |
| Много прокси или IP | Да, через прокси SOCKS5, HTTP CONNECT или выходные узлы Tailscale ([копии через прокси](proxies.md), [примечания](#cashpilot-notes)) | Да ([README][m4b-features], [код][m4b-multiproxy]) | Да ([README][igm-features], [compose][igm-proxy]) | Да, это его главная функция ([README][ii-readme-top]) | Нет | Нет |
| Заработок | <!-- n:collectors -->21<!-- /n --> сборщик читает балансы из ваших аккаунтов у провайдеров и хранит историю | Оценки из диапазонов каталога, а не данные аккаунта ([код][m4b-earnings]) | В скриптах ничего не найдено | Нет | Нет | Нет |
| Выплаты | Предлагает выплату, когда баланс падает, и записывает её, когда вы подтверждаете ([схема][cp-payouts]) | Нет | Нет | Нет | Нет | Нет |
| Получение ежедневных наград | Нет | Да, sidecar-контейнеры ([README][m4b-features]) | Да ([README][igm-features], [compose][igm-sidecars]) | Нет | Нет | Нет |
| Учётные данные при хранении | Зашифрованы (Fernet) в базе данных UI. Начиная с v3.1.0 ключ может храниться вне папки данных, как секрет Docker или из менеджера секретов ([примечания](#cashpilot-notes)) | Зашифрованы (Fernet); файл ключа лежит в каталоге данных ([код][m4b-crypto]) | Зашифрованы (AES-256 через openssl); файл ключа лежит рядом с хранилищем ([код][igm-encryptor]) | Открытым текстом в `properties.conf`; некоторые пароли передаются как аргументы `docker run` ([скрипт][ii-password-arg]) | Открытым текстом в `.env` ([файл][cf-env]) | Параметры дополнения, которые Supervisor хранит в `/data/options.json` ([документация HA][ha-options]) |
| Настройки контейнеров приложений для заработка | Возможности отброшены, кроме тех, что выдаёт каталог; `no-new-privileges`, ограничение pids; привилегированный режим отклоняется ([примечания](#cashpilot-notes)) | `no-new-privileges` на каждом непривилегированном сервисе ([код][m4b-nnp]); контейнер прокси привилегированный с `NET_ADMIN` ([шаблон][m4b-tun]) | На сервисах приложений ничего не задано; Mysterium получает `NET_ADMIN` ([compose][igm-hosting-myst]); контейнер прокси получает `NET_ADMIN`, с `no-new-privileges` и ограничением pids ([compose][igm-proxy]) | Ebesucher работает с `seccomp=unconfined` ([скрипт][ii-seccomp]); контейнеры прокси и Mysterium получают `NET_ADMIN` | Ничего не задано | Ни одно дополнение не запрашивает привилегированный режим, сеть хоста или доступ к Docker API ([пример конфигурации][ha-config]) |
| Куда смонтирован сокет Docker | В прокси сокета, который фильтрует каждый вызов, и в одноразовый контейнер, когда вы переносите старую установку ([примечания](#cashpilot-notes)) | Watchtower ([шаблон][m4b-watchtower]) | При включённом IGM Guard, как по умолчанию в новых установках: прокси сокета (sockguard) во внутренней сети, к которому обращается Watchtower ([compose][igm-sockguard]). Если это переключение не удаётся, IGM сообщает об этом, и у Watchtower остаётся сырой сокет ([код][igm-guard-switch]). При выключенном Guard: Watchtower, с сырым сокетом ([compose][igm-watchtower-raw]). Корневая файловая система Watchtower только для чтения, и он задаёт `no-new-privileges` ([compose][igm-watchtower]) | Четыре вспомогательных контейнера для перезапуска ([скрипт][ii-sock-helper]) и Watchtower ([скрипт][ii-watchtower]) | Portainer, опубликованный на портах 8000, 9000 и 9443 на всех интерфейсах ([compose][cf-portainer]), и два Watchtower ([compose][cf-watchtower-ps], [compose][cf-watchtower-efm]) | Никуда |
| Теги образов | Каждый образ приложения для заработка из каталога, который может развернуть воркер (<!-- n:digest_pinned -->31<!-- /n --> из <!-- n:docker -->31<!-- /n -->), закреплён по digest, что проверяет тест ([тест][cp-pin-test]). [Собственный сервис](custom-services.md) может использовать тег без digest | Все 15 образов приложений используют `:latest` ([пример][m4b-image]); контейнер прокси закреплён на v2.6.0, Watchtower на `:1` | В основном без тега, поэтому Docker использует `latest` ([compose][igm-hosting]). Несколько приложений получают тег из `apps.json`, например `:alpine` у EarnApp на всех платформах и теги ARM у Traffmonetizer ([apps][igm-apps]) | В основном `:latest` ([пример][ii-seccomp]); EarnApp `:lite`, Honeygain закреплён на 0.6.6 при работе через прокси на amd64 ([скрипт][ii-honeygain]), у Traffmonetizer теги по архитектурам на ARM; Watchtower `:nightly` | `:latest` или без тега, кроме EarnApp `:lite` ([compose][cf-compose]) | Одна версия на дополнение, повышается ежедневной задачей CI ([workflow][ha-bump], [пример][ha-dockerfile]) |
| Обновление образов приложений | Начиная с v3.2.1 — ежедневная проверка, которую вы настраиваете для парка, машины или приложения: выключено, только уведомлять или обновлять автоматически. Новые установки начинают с автоматического обновления, обновлённые — с выключенной проверки. Образы, закреплённые по digest, пропускаются. Новый контейнер, который сбоит в течение 2 минут, заменяется старым, и вам сообщают, если старый не запускается ([обновления образов](image-updates.md), [код][cp-image-updates]) | Watchtower ([шаблон][m4b-watchtower]) | Watchtower каждые 4 часа ([compose][igm-watchtower]) | Watchtower раз в день, если вы его включите ([скрипт][ii-watchtower]) | Два Watchtower, каждый ограничен одним приложением, PacketStream ([compose][cf-watchtower-ps]) и EarnFM ([compose][cf-watchtower-efm]); остальные 9 приложений не обновляются | Обновления дополнений Home Assistant |
| Изоляция LAN | Включена по умолчанию для новых установок на Docker, но не на Podman ([изоляция](isolation.md#lan-isolation-by-default), [примечания](#cashpilot-notes)) | Собственная подсеть моста ([конфигурация][m4b-subnet]), которая не блокирует LAN | IGM Guard, включён по умолчанию для новых установок начиная с 3.0.0-beta.10. Таблица брандмауэра отбрасывает частные диапазоны, диапазон tailnet, link-local-метаданные и трафик к хосту ([код][igm-guard]). В установке, где приложения IGM уже работают, он остаётся выключенным, пока вы его не включите ([код][igm-guard-mode], [примечания к выпуску][igm-release]) | Ничего не найдено | Ничего не найдено | Ничего не найдено |
| ARM | UI и воркер для arm64, с проверкой платформы перед каждым развёртыванием ([ARM](arm.md)) | Бинарники для arm64 и armv7 ([выпуск][m4b-release]) | README утверждает поддержку amd64 и arm64, arm32 с ограничениями, и настраивает QEMU ([README][igm-arch]) | Нужна эмуляция binfmt для образов только под amd64 ([README][ii-arm]) | README говорит, что на Raspberry Pi не работает ([README][cf-raspberry]) | Зависит от дополнения; ProxyRack только для amd64 ([конфигурация][ha-proxyrack]) |
| Интерфейс | Веб-интерфейс, плюс клиенты Desktop, Android, MCP и Home Assistant | CLI, меню и локальная веб-панель, по умолчанию привязанная к 127.0.0.1 ([код][m4b-bind]) | CLI, меню и, по словам README, веб-интерфейс на порту 4747, доступный из LAN ([README][igm-webui]) | Нет, это скрипт | Страница закладок на порту 80 плюс Portainer ([README][cf-ui]) | Панель дополнения Home Assistant |
| Последний выпуск | v3.6.0, 2026-12-08 | 5.1.2, 2026-11-20. На этой странице сравнивается 5.0.0 | 3.0.0-beta.10, 2026-12-04 | Версионированных выпусков нет | v1.10, 2024-07-17 | 2.0.10, 2026-11-17. На этой странице сравнивается 2.0.6 |
| Исходящие вызовы помимо приложений | Проверка обновлений, определение публичного IP, курсы валют и ончейн-балансы ([примечания](#cashpilot-notes)) | Выпуски GitHub для проверки обновлений ([код][m4b-updater]); Docker Hub и ghcr.io для проверки тегов образов ([код][m4b-registry]); при запуске проверки IP — `api.ipify.org`, `ifconfig.me` или `icanhazip.com` для вашего публичного IP и `ip-api.com` по простому HTTP для оценки IP ([код][m4b-ipscore]) | Выпуски GitHub ([код][igm-version]); `api.ipify.org`, `ifconfig.me` или `icanhazip.com` для вашего публичного IP ([код][igm-ifconfig]); `ip-api.com` по простому HTTP для оценки IP ([код][igm-ipscore]). Закрытый бинарник не проверялся | Ничего не найдено | Ничего не найдено | Ничего не найдено |

### Примечания к столбцу CashPilotClub { #cashpilot-notes }

- **Много прокси или IP.** Начиная с v1.69.0 CashPilotClub запускает дополнительные копии сервиса, уже развёрнутого на воркере, каждую через свой прокси. SOCKS5 и HTTP CONNECT передают только TCP: туннель выпускает только TCP на порт прокси, поэтому UDP-ретрансляция SOCKS5 отбрасывается. Выходной узел Tailscale передаёт и UDP. Приложение для заработка делит сетевое пространство имён с контейнером туннеля ([код][cp-proxy-deploy]). Это пространство имён выпускает только loopback, туннель и собственное соединение туннеля с прокси: TCP на его адрес и порт или помеченные пакеты tailscaled ([брандмауэр туннеля][cp-tunnel-fw]). Начиная с v3.2.1 копия, у которой есть `NET_ADMIN`, `NET_RAW` или `/dev/net/tun`, получает собственное пространство имён во внутренней сети, единственный выход из которой — шлюз. Шлюз применяет эти правила в своём собственном пространстве имён, вне досягаемости копии ([изолированные туннели](proxies.md#copies-that-need-net_admin-or-net_raw)). Поэтому неработающий прокси останавливает приложение для заработка, а не допускает утечку его трафика ([как это работает](proxies.md#how-it-works)). Сервис не может работать через прокси, если ему нужны сеть хоста, опубликованные порты, GPU, устройство хоста, кроме `/dev/net/tun`, или `SYS_ADMIN`, или если его условия запрещают прокси или контейнеры. Кроме того, копия не может делить папку хоста с оригиналом. Начиная с v3.2.1 `NET_ADMIN`, `NET_RAW` и `/dev/net/tun` работают после того, как владелец отметит каждый из них; раньше каждый из них отклонялся. Сервис, условия которого позволяют приостановить аккаунт (Honeygain), раньше работал, а теперь тоже требует отметки. Поэтому начиная с v3.2.1 <!-- n:noproxy -->15<!-- /n --> из <!-- n:docker -->31<!-- /n --> приложений для заработка зарабатывают только с собственного IP сервера ([что не может](proxies.md#what-cannot-run-through-a-proxy)).
- **Заработок.** Некоторым сборщикам нужна cookie или токен, скопированные из браузера, и некоторые из них истекают. В руководстве каждого сервиса сказано, каким именно.
- **Учётные данные при хранении.** По умолчанию UI хранит файл ключа шифрования в том же томе данных, что и базу данных ([код][cp-fernet]). Начиная с v3.1.0 `CASHPILOT_ENCRYPTION_KEY_FILE` выносит ключ оттуда, например в секрет Docker или менеджер секретов. Тогда UI отказывается запускаться с ключом, который не расшифровывает ничего из сохранённых учётных данных ([руководство](encryption-key.md)). Учётные данные приложений для заработка доходят до каждого воркера как переменные окружения контейнера, поэтому по умолчанию в конфигурации Docker этого воркера они в открытом виде (`docker inspect`). Начиная с v3.1.0, при `CASHPILOT_EARNER_SECRETS=file`, воркер не допускает в эту конфигурацию пароли большинства приложений для заработка из каталога ([руководство](earner-secrets.md)).
- **Настройки контейнеров приложений для заработка.** Воркер отбрасывает все возможности, а затем возвращает те, что каталог указывает для сервиса. Он задаёт `no-new-privileges` и ограничение pids и отклоняет привилегированные контейнеры ([код][cp-hardening], [код][cp-privileged], [настройки безопасности](security-defaults.md)). Mysterium работает в собственном сетевом пространстве имён на мосте за барьером с `NET_ADMIN`, `SETUID` и `SETGID`, на образе, закреплённом по digest ([каталог][cp-myst]). Необязательная среда выполнения gVisor может добавить ядро в пространстве пользователя ([среды выполнения](security-defaults.md#container-runtimes-gvisor-where-it-works)).
- **Сокет Docker.** Начиная с v1.71.0 у воркера нет сокета. Его держит прокси сокета: `drumsergio/cashpilot-socket-proxy` с политикой sockguard, встроенной в образ ([compose][cp-sock]). Защиту обеспечивает его фильтрация. Его монтирование `:ro` её не обеспечивает, потому что привязка Unix-сокета только для чтения всё равно даёт полный доступ к Docker API. Воркер получает отфильтрованную копию, которая отклоняет привилегированные контейнеры, привязки `/` или сокета, а также возможности или устройства вне каталога ([прокси сокета](security-defaults.md#docker-socket-proxy)). Приложение для заработка никогда не получает сокет ([код][cp-mounts]). Начиная с sockguard 2.4.10 прокси привязывает путь хоста из списка только как сам этот путь, поэтому символическая ссылка, подброшенная в разрешённую папку, никуда не ведёт, а начиная с v4.0.2 `cashpilot-socket-proxy` при запуске отклоняет вложенные пути в `CASHPILOT_PROXY_BIND_MOUNTS` и `CASHPILOT_COMPOSE_DIR` ([подробности](security-defaults.md#docker-socket-proxy)). Листинги TrueNAS и Cosmos, а также воркер Unraid, установленный до появления шаблона с прокси, по-прежнему монтируют в воркер сырой сокет ([магазины приложений](app-stores.md)).
- **Изоляция LAN.** Включена по умолчанию начиная с v1.70.0, для новых установок и для обновлённых установок без приложений для заработка на мосте Docker по умолчанию. Воркер ставит приложения для заработка на собственный мост и пишет для него таблицу брандмауэра ([код][cp-fence]). Таблица отбрасывает частные диапазоны, диапазон tailnet, облачные метаданные, подключённые подсети хоста и сам хост. При включённом определении публичного IP она также отбрасывает публичный IP дома ([изоляция](isolation.md#lan-isolation-by-default)). Обновлённая установка, чьи приложения для заработка уже стоят на мосте по умолчанию, остаётся там, пока вы не нажмёте **Turn on isolation** (Включить изоляцию). `CASHPILOT_ISOLATION=off` выключает её. При заданном `CASHPILOT_CONTAINER_NETWORK` CashPilotClub не пишет барьер для этой сети, и правила брандмауэра на вас. В Podman барьера нет, и страница парка об этом сообщает ([режимы](isolation.md#modes), [код][cp-fence-mode]). Начиная с 2.0.7 Mysterium тоже за барьером. Узел, развёрнутый до 2.0.6 включительно, остаётся в сети хоста, пока вы его не переразвернёте ([Mysterium за барьером](mysterium-fence.md)). Проверка показывает, до чего могут достучаться приложения для заработка ([проверка](isolation-check.md)).
- **Исходящие вызовы.** Помимо самих приложений, CashPilotClub обращается к:
    - выпускам GitHub раз в день для проверки обновлений (`CASHPILOT_UPDATE_CHECK=off` это отключает, [код][cp-update]).
    - `api.ipify.org`, `ifconfig.me` или `icanhazip.com` раз в час с каждого воркера, чтобы узнать его публичный IP (`CASHPILOT_EGRESS_DETECT=off` это отключает, [код][cp-egress]).
    - CoinGecko и Frankfurter для курсов валют ([код][cp-rates]).
    - mempool.space, api.kaspa.org и публичным RPC-узлам Ethereum, Ethereum Classic, Polygon и Solana для [ончейн-балансов](onchain.md).
    - iptoasn.com за таблицей имён сетей CashPilotClub, не чаще раза в неделю, пока на воркере включена [активность](activity.md#network-names-and-countries) или проверки IP не выключены ([код][cp-ipgeo]).
    - GitHub (raw.githubusercontent.com), check.torproject.org и spamhaus.org за списками для [качества IP](ip-quality.md), не чаще раза в день (список Tor — каждые 6 часов). Внешний IP-адрес не отправляется. Settings → IP checks → Off (Настройки → Проверки IP → Выключено) это отключает.
    - proxycheck.io, api.ipapi.is и api.abuseipdb.com, только когда владелец переключает проверки IP в онлайн-режим. Каждый получает внешний IP-адрес, который он проверяет ([качество IP](ip-quality.md#the-online-services)).
    - каждому провайдеру, для сборщиков.

    Панель сама отдаёт свои шрифты и Chart.js, поэтому при просмотре страницы обращений к CDN нет.

Ни один из проектов не отправляет телеметрию использования в коде, который мы прочитали. Закрытый бинарник IGM прочитать было невозможно.

Каждый проект здесь передаёт учётные данные приложений в контейнеры как переменные окружения, а InternetIncome некоторые передаёт ещё и как аргументы команды, поэтому на хосте, где работают приложения, они лежат открытым текстом в конфигурации контейнера Docker (`Env` и `Args` в `docker inspect`) и доступны всем, у кого есть доступ к Docker. Начиная с v3.1.0 CashPilotClub может по желанию не допускать туда пароли большинства приложений для заработка из каталога (см. примечания к столбцу CashPilotClub). Строка «Учётные данные при хранении» описывает только сохранённую копию.

## Как мы считали { #how-we-counted }

- **CashPilotClub.** Сервисы в каталоге со статусом active или beta и образом Docker, без учёта вычислений на GPU и майнинг-пулов. Число на этой странице берётся из `cashpilot-tools-catalog generate-readme-tables`, и CI падает, если оно расходится.
- **money4band 5.0.0.** По одному файлу JSON на приложение в `config/catalog/supported/`: 15. «35 apps» в README учитывает также каталог сообщества, который по умолчанию выключен ([конфигурация][m4b-community]), приложения без образа Docker и исключённые приложения.
- **IGM.** Записи в `apps.json`: 20, все включены. Контейнер прокси, Watchtower и sidecar-контейнеры для получения наград не учитываются.
- **InternetIncome.** Каждый блок с комментарием `# Starting ... container` в `internetIncome.sh`, кроме блоков прокси и Watchtower: 26. Блоки Chrome и Firefox для Ebesucher — одно приложение, как и EarnFM с EarnFM Fleetshare, которые используют один аккаунт EarnFM. Блок расширений Depin запускает Grass и Gradient ([скрипт][ii-depin]), два приложения. Итого 25. Таблица в README перечисляет 30 приложений, у некоторых из них есть только ссылка для регистрации.
- **CashFactory.** Сервисы заработка в `docker-compose.yml`: 11. Portainer, веб-сервер и два Watchtower не учитываются. Один сервис закомментирован.
- **Дополнения HA.** Папки дополнений с файлом конфигурации: 10. Девять используют `config.yaml`, а EarnFM использует `config.yml` ([EarnFM][ha-earnfm]).
- **Неработающие провайдеры.** Провайдер считается неработающим, если наша страница [закрытых сервисов](discontinued-services.md) указывает его как неработающего. Pawns тоже считается: на его собственной странице сказано, что он больше не предлагает делиться трафиком ([Pawns][pawns-end]). Каждый список мы проверили 2026-12-09.

Мы не проверяли, платит ли до сих пор каждое приложение из каждого списка.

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
