---
source_hash: 66d4fbfd102f
---
# Магазини застосунків { #app-stores }

CashPilotClub можна встановити з магазину застосунків кількох систем для домашніх серверів.
Пакунки з локальним воркером встановлюють панель (`drumsergio/cashpilot`) і воркер
(`drumsergio/cashpilot-worker`), який запускає й зупиняє контейнери
сервісів. Шаблони Unraid, а також пакети CasaOS і Runtipi також
встановлюють проксі сокета Docker з `docker-compose.yml`, тому їхній воркер
ніколи не тримає «сирий» сокет Docker. Застосунок TrueNAS і
пакет у відкритому pull request до магазину застосунків CasaOS досі монтують сокет Docker
безпосередньо у воркер.

Хоч яким магазином ви користуєтеся, тримайте панель у своїй LAN або VPN. Вона може віддавати команди
воркеру, а воркер керує Docker на хості. Там, де воркер сам тримає
сокет, це означає root на хості.

## Уже доступно { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Для Unraid потрібна ліцензія. Якщо у вас її ще немає, ви можете купити її за нашим [реферальним посиланням](https://unraid.net/pricing?via=b4de8c). Реферальне посилання: CashPilotClub отримує 10% вартості ліцензії, без додаткових витрат для вас.

Знайдіть **CashPilotClub** на вкладці Apps і встановіть три шаблони:
`cashpilot` (панель), `cashpilot-socket-proxy` і `cashpilot-worker`.

1. Установіть `cashpilot-socket-proxy` (`drumsergio/cashpilot-socket-proxy`). Це єдиний контейнер, який монтує `/var/run/docker.sock`, лише для читання. Він не має мережі, а політика sockguard і її дайджест вбудовані в образ.
2. Установіть `cashpilot`, потім `cashpilot-worker`. Задайте однаковий `CASHPILOT_API_KEY` в обох. Worker і проксі мають спільну папку хоста `/var/run/cashpilot-docker`, де проксі віддає відфільтрований сокет і пише `policy.digest`.

Воркер за замовчуванням відгороджує свої застосунки для заробітку бар'єром від вашої LAN (**LAN isolation** має значення
`auto`). Встановіть **Settings**, **Docker**, **Preserve user defined networks** на
**Yes**, інакше після кожного перезавантаження застосунки для заробітку залишатимуться вимкненими, доки воркер не
поверне їх назад.

Встановлення, зроблене до появи проксі, залишає свій воркер на «сирому» сокеті, бо
Community Applications ніколи не змінює встановлений контейнер. Щоб перенести його:

1. Зупиніть `cashpilot-worker`.
2. Позначте мітками те, що створив старий воркер, щоб воркер і далі міг керувати цим
   через проксі. Ця команда запускається один раз із «сирим» сокетом і завершується:

   Цей крок запускає інструмент міграції з 3.x, тому використовує тег воркера `3` (останній випуск 3.x). В образах воркера 4.x його немає.

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:3 -m app.owner_migrate
   ```

   Вона зберігає копію кожного тома, який переносить, як `<volume>-pre-isolation`.
   Перевірте, що вона виконалася успішно: `echo $?` одразу після неї має вивести `0`. Якщо
   виводиться щось інше, прочитайте вивід команди, усуньте причину й запустіть
   ту саму команду знову. Кожен крок записується в папку `cashpilot-migrate`,
   тож повторний запуск завершить те, що почав невдалий. Не встановлюйте
   проксі, доки команда не завершиться з кодом `0`.

   Потім прочитайте останній рядок її виводу. *Migration complete* означає, що
   воркер може керувати всім через проксі. *Migration done, with N
   thing(s) left as they were* означає, що команда знайшла щось, чого не змогла
   перенести, наприклад том або мережу, які використовує також контейнер, що його воркер не
   розгортав. Рядки над ним називають кожен такий об'єкт і команду, яка
   його звільняє. Виконайте ці команди й міграцію знову, доки останній рядок
   не стане *Migration complete*. Об'єкт, який ви залишите як є, і далі працює, але
   воркер не може керувати ним через проксі.
3. Встановіть `cashpilot-socket-proxy`, як описано вище.
4. Змініть `cashpilot-worker`: видаліть шлях **Docker Socket** і додайте з поточного шаблону шлях **Filtered socket**, `DOCKER_HOST` і додатковий параметр `--label cashpilot.deployed-by=worker`. Або видаліть контейнер і встановіть шаблон знову з тією самою папкою **Data**. Задайте в **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) ту саму версію `X.Y.Z`, що й у проксі. Задайте **Repository** панелі `drumsergio/cashpilot:X.Y.Z`.

Шаблони в https://github.com/GeiserX/CashPilot/tree/main/unraid закріплюють панель, проксі сокета і worker на точному релізі. Установлені контейнери зберігають свої збережені теги образів. Щоб оновитися:

1. Зупиніть `cashpilot-worker`.
2. Змініть `cashpilot-socket-proxy`, задайте в **Repository** (`drumsergio/cashpilot-socket-proxy:X.Y.Z`) цільову версію і натисніть **Apply**. Якщо ви оновлюєтеся з 3.x, також очистіть **Post Arguments** (`serve --config /config/sockguard.yaml`) і видаліть невикористовуваний шлях `/config` **Policy**. Кроки описано в UPGRADING.md: https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#unraid-saved-cashpilot-socket-proxy-template
3. Змініть `cashpilot-worker`, задайте в **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) ту саму версію і натисніть **Apply**.
4. Задайте в **Repository** панелі (`drumsergio/cashpilot:X.Y.Z`) ту саму версію і натисніть **Apply**.

### TrueNAS SCALE { #truenas-scale }

CashPilotClub є в train **community** TrueNAS. Відкрийте Apps, потім Discover Apps,
і знайдіть **CashPilotClub**.

Визначення застосунку підтримується за адресою
https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot і закріплює
точний дайджест образу. Власні боти TrueNAS переводять його на нові випуски, тому він може
відставати на кілька випусків від найновішого CashPilotClub.

## Очікує на перевірку { #waiting-for-review }

### CasaOS { #casaos }

Pull request до магазину застосунків CasaOS відкрито:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

Поки його не злито, встановіть застосунок як власний: у CasaOS виберіть App Store,
потім Custom Install, потім Import і вставте вміст
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

Потрібна CasaOS 0.4.5 або новіша: починаючи з цього випуску її менеджер застосунків побудовано на
Docker Compose 2.23, який читає політику проксі сокета з файлу.
Старіші версії її відкидають, і тоді воркер не може дістатися до Docker.

Цей файл закріплює точний випуск. Перш ніж імпортувати його, задайте обидва теги образів
(`drumsergio/cashpilot` і `drumsergio/cashpilot-worker`) на найновіший
випуск з https://github.com/GeiserX/CashPilot/releases. Політика проксі
у файлі стежить за `main`; якщо сторінка стану воркера каже, що його політика
застаріла, імпортуйте файл знову.

### Umbrel { #umbrel }

https://github.com/getumbrel/umbrel-apps/pull/6469

Пакунок CashPilotClub для Umbrel встановлює панель через шлюз застосунків Umbrel. Під час першого запуску використайте пароль, показаний Umbrel, як токен налаштування CashPilotClub. Виберіть власний пароль для облікового запису власника CashPilotClub. Щоб запускати сервіси, під’єднайте на сторінці Парку воркер на окремому комп’ютері з Linux або віртуальній машині.

## Підготовлено, ще не подано { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

Пакет готовий у
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
— але його ще немає в магазині застосунків Runtipi. Щоб користуватися ним уже зараз, додайте магазин
застосунків GeiserX у Runtipi, у розділі **Settings**, **App stores**:
https://github.com/GeiserX/runtipi-appstore

Його застосунок CashPilotClub встановлює той самий проксі сокета. Він зберігає назви сервісів
і папки даних своїх старіших версій, тож оновлення замінює їх на місці.

## Інші системи { #other-systems }

Для будь-якої іншої системи використовуйте `docker-compose.yml` з репозиторію, як описано в розділі
[Перші кроки](getting-started.md).
