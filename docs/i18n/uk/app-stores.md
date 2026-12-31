---
source_hash: 0aca8b8904ef
---
# Магазини застосунків { #app-stores }

CashPilotClub можна встановити з магазину застосунків кількох систем для домашніх серверів.
Пакунки з локальним воркером встановлюють панель (`drumsergio/cashpilot`) і воркер
(`drumsergio/cashpilot-worker`), який запускає й зупиняє контейнери
сервісів. Шаблони Unraid, застосунок Umbrel, а також пакети CasaOS і Runtipi також
встановлюють проксі сокета Docker з `docker-compose.yml`, тому їхній воркер
ніколи не тримає «сирий» сокет Docker. Застосунок TrueNAS, пакет у Cosmos і
пакет у відкритому pull request до магазину застосунків CasaOS досі монтують сокет Docker
безпосередньо у воркер.

Хоч яким магазином ви користуєтеся, тримайте панель у своїй LAN або VPN. Вона може віддавати команди
воркеру, а воркер керує Docker на хості. Там, де воркер сам тримає
сокет, це означає root на хості.

## Уже доступно { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Для Unraid потрібна ліцензія. Якщо у вас її ще немає, ви можете купити її за нашим [реферальним посиланням](https://unraid.net/pricing?via=b4de8c). Реферальне посилання: CashPilotClub може отримати комісію без додаткових витрат для вас.

Знайдіть **CashPilot** на вкладці Apps і встановіть три шаблони:
`cashpilot` (панель), `cashpilot-socket-proxy` і `cashpilot-worker`.

1. Установіть `cashpilot-socket-proxy` (`drumsergio/cashpilot-socket-proxy`). Це єдиний контейнер, який монтує `/var/run/docker.sock`, лише для читання. Він не має мережі, а політика sockguard і її дайджест вбудовані в образ.
2. Установіть `cashpilot`, потім `cashpilot-worker`. Задайте однаковий `CASHPILOT_API_KEY` в обох. Воркер і проксі мають спільну папку хоста `/var/run/cashpilot-docker`, де проксі віддає відфільтрований сокет і пише `policy.digest`.

У новому встановленні воркер за замовчуванням відгороджує свої застосунки для заробітку бар'єром від вашої LAN (**LAN isolation** має значення
`auto`). Встановіть **Settings**, **Docker**, **Preserve user defined networks** на
**Yes**, інакше після кожного перезавантаження застосунки для заробітку залишатимуться вимкненими, доки воркер не
поверне їх назад.

Встановлення, зроблене до появи проксі, залишає свій воркер на «сирому» сокеті, бо
Community Applications ніколи не змінює встановлений контейнер. Щоб перенести його:

1. Зупиніть `cashpilot-worker`.
2. Позначте мітками те, що створив старий воркер, щоб воркер і далі міг керувати цим
   через проксі. Ця команда запускається один раз із «сирим» сокетом і завершується:

   У цьому прикладі для міграції перед оновленням використано воркер 3.x.
   Воркер 4.0 також виконує цю міграцію. Його команда `python -m app.owner_migrate`
   викликає `cashpilot migrate-owners`.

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

Шаблони в https://github.com/GeiserX/CashPilot/tree/main/unraid закріплюють панель, проксі сокета і воркер на точному релізі. Установлені контейнери зберігають свої збережені теги образів. Щоб оновитися:

1. Спочатку зробіть резервну копію. Дотримуйтеся розділу [Резервна копія перед будь-якими змінами](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#back-up-before-changing-anything). Автоматична резервна копія лежить на тому самому диску, що й дані, тому вона не замінює цю. В Unraid контейнер панелі називається `cashpilot`: там, де в команді резервного копіювання вказано `cashpilot-ui`, пишіть `cashpilot`. Там, де крок використовує `docker compose stop`, натомість зупиніть контейнери на сторінці **Docker**.
2. Зупиніть `cashpilot-worker`.
3. Задайте в **Repository** панелі (`drumsergio/cashpilot:X.Y.Z`) цільову версію і натисніть **Apply**.
4. Змініть `cashpilot-socket-proxy`, задайте в **Repository** (`drumsergio/cashpilot-socket-proxy:X.Y.Z`) цільову версію і натисніть **Apply**. (Якщо ви оновлюєтеся з 3.x, також очистіть **Post Arguments** `serve --config /config/sockguard.yaml` і видаліть невикористовуваний шлях `/config` **Policy**; див. `UPGRADING.md`.)
5. Змініть `cashpilot-worker`, задайте в **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) ту саму версію і натисніть **Apply**.
6. Якщо у вас є воркери на інших хостах, під час резервного копіювання ви зупинили і їх. Оновіть їх і запустіть знову: [Оновлення кожного воркера та його проксі сокета](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#upgrade-each-worker-and-its-socket-proxy).

### TrueNAS SCALE { #truenas-scale }

CashPilotClub є в train **community** TrueNAS. Відкрийте Apps, потім Discover Apps,
і знайдіть **CashPilot**.

Визначення застосунку підтримується за адресою
[truenas/apps](https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot) і закріплює
точний дайджест образу. Власні боти TrueNAS переводять його на нові випуски, тому він може
відставати на кілька випусків від найновішого CashPilotClub.

Наразі його воркер монтує сокет Docker безпосередньо, без проксі сокета. У
каталозі TrueNAS відхилили проксі для одного лише цього застосунку
([truenas/apps#6861](https://github.com/truenas/apps/pull/6861)): там хочуть єдину схему проксі сокета
для всіх застосунків каталогу, які використовують сокет Docker. Поки її немає,
встановлюйте через Docker Compose, якщо вам потрібен проксі
([Перші кроки](getting-started.md)).

### Cosmos { #cosmos }

CashPilotClub є в магазині Cosmos ServApps під назвою **CashPilot**.
Пакет зберігається у власному репозиторії магазину, за адресою
[cosmos-servapps-official](https://github.com/azukaar/cosmos-servapps-official/tree/master/servapps/CashPilot),
і наразі він відстає від інших наших способів встановлення:

- Він запускає `drumsergio/cashpilot:latest` і `drumsergio/cashpilot-worker:latest`,
  тож встановлення отримує ту збірку, на яку ці теги вказують у цей момент.
- Він монтує `/var/run/docker.sock` безпосередньо у воркер, без проксі
  сокета. Там воркер має root на хості.

Pull request, який додає проксі сокета й закріплює теги образів, очікує
на перевірку ([cosmos-servapps-official#357](https://github.com/azukaar/cosmos-servapps-official/pull/357)).
Поки його не злито, встановлюйте натомість через Docker Compose
([Перші кроки](getting-started.md)).

### Umbrel { #umbrel }

Додайте магазин застосунків спільноти GeiserX в umbrelOS: відкрийте App Store, натисніть
меню **⋯**, виберіть **Community App Stores** і вставте
https://github.com/GeiserX/umbrel-app-store

Потім встановіть CashPilotClub із цього магазину. Він встановлює панель, проксі сокета
Docker і воркер з назвою `umbrel`, тож ви можете розгортати застосунки для заробітку на
самому Umbrel. Лише проксі монтує сокет Docker umbrelOS, тільки для читання, а
застосунки для заробітку відгороджені бар'єром від вашої LAN і від Umbrel. Umbrel оновлює
воркер разом із застосунком. Воркери на інших машинах можна під'єднати на
сторінці Парку.

Під час першого відкриття використайте пароль, який показує Umbrel, як токен налаштування
CashPilotClub. Потім виберіть власний пароль власника CashPilotClub.

Перш ніж видаляти застосунок, видаліть кожен застосунок для заробітку з панелі.
umbrelOS видаляє застосунок без кроку, який міг би видалити застосунки для заробітку, тож
вони й далі працювали б без воркера, який підтримує їхній бар'єр.
[Повне видалення CashPilotClub](uninstall.md#umbrel) прибирає ті, що залишилися.

## Очікує на перевірку { #waiting-for-review }

### CasaOS { #casaos }

Pull request до магазину застосунків CasaOS відкрито:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

Поки його не злито, встановіть застосунок як власний: у CasaOS виберіть App Store,
потім Custom Install, потім Import і вставте вміст
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

Використовуйте CasaOS 0.4.5 або новішу.

Файл закріплює панель, проксі сокета і воркер на тому самому точному
випуску. Тримайте всі три теги однаковими. Образ проксі містить політику
для цього воркера.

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
