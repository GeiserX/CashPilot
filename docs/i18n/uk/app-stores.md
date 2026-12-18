---
source_hash: 07950ab5fb39
---
# Магазини застосунків { #app-stores }

CashPilot можна встановити з магазину застосунків кількох систем для домашніх серверів.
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

Знайдіть **CashPilot** на вкладці Apps і встановіть три шаблони:
`cashpilot` (панель), `cashpilot-socket-proxy` і `cashpilot-worker`.

Залиште папку **Policy** проксі за замовчуванням,
`/mnt/user/appdata/cashpilot-socket-proxy`. Команди нижче, огляд шаблону
та кроки оновлення воркера використовують саме цю папку. В іншій папці
проксі не знайде політики й не надаватиме сокет.

1. Запишіть політику проксі з термінала Unraid. Команда є в огляді шаблону
   `cashpilot-socket-proxy`. Вона записує
   `/mnt/user/appdata/cashpilot-socket-proxy/sockguard.yaml.new` з образу
   воркера й виводить відбиток політики. Якщо команда завершилася з помилкою,
   зупиніться тут. Після її успішного виконання перемістіть файл на місце.

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```
2. Встановіть `cashpilot-socket-proxy`. Це єдиний контейнер, який монтує
   `/var/run/docker.sock`, лише для читання, і він не має мережі.
3. Встановіть `cashpilot`, потім `cashpilot-worker`. Задайте однаковий
   `CASHPILOT_API_KEY` в обох і вкажіть відбиток у полі воркера
   **Proxy policy fingerprint**. Воркер і проксі спільно використовують папку
   хоста `/var/run/cashpilot-docker`, де проксі надає відфільтрований
   сокет.

Воркер за замовчуванням відгороджує свої застосунки для заробітку бар'єром від вашої LAN (**LAN isolation** має значення
`auto`). Встановіть **Settings**, **Docker**, **Preserve user defined networks** на
**Yes**, інакше після кожного перезавантаження застосунки для заробітку залишатимуться вимкненими, доки воркер не
поверне їх назад.

Встановлення, зроблене до появи проксі, залишає свій воркер на «сирому» сокеті, бо
Community Applications ніколи не змінює встановлений контейнер. Щоб перенести його:

1. Зупиніть `cashpilot-worker`.
2. Позначте мітками те, що створив старий воркер, щоб воркер і далі міг керувати цим
   через проксі. Ця команда запускається один раз із «сирим» сокетом і завершується:

   Замініть `X.Y.Z` версією з поточного шаблону воркера.

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:X.Y.Z -m app.owner_migrate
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
4. Відредагуйте `cashpilot-worker`: видаліть шлях **Docker Socket** і додайте з поточного
   шаблону шлях **Filtered socket**, `DOCKER_HOST`, відбиток і
   додатковий параметр `--label cashpilot.deployed-by=worker`. Або видаліть контейнер і встановіть шаблон знову з тією
   самою папкою **Data**.
   У полі **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) вкажіть ту саму версію `X.Y.Z`, яку використали для політики.
   У полі **Repository** панелі вкажіть `drumsergio/cashpilot:X.Y.Z`.

Шаблони в https://github.com/GeiserX/CashPilot/tree/main/unraid закріплюють точні версії панелі й воркера. Установлені контейнери зберігають свої теги образів. Щоб оновити застосунок, спочатку зупиніть воркер і візьміть із поточного шаблону проксі команду політики для цільової версії.

1. Знову виконайте команду політики. Перед записом нового кандидата вона видаляє
   кандидата з попереднього запуску. Якщо команда завершилася з помилкою, зупиніться тут.
2. Порівняйте два файли й прочитайте, що змінюється:

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && diff 'sockguard.yaml' 'sockguard.yaml.new'
   ```

3. Переглянувши diff, окремо виконайте цю команду, щоб перемістити новий файл
   на місце.

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```

   Після активації політики перезапустіть `cashpilot-socket-proxy`. Одночасно змініть у воркері **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) на цільову версію, а **Proxy policy fingerprint** — на новий відбиток. Укажіть ту саму версію в полі **Repository** (`drumsergio/cashpilot:X.Y.Z`) панелі.

### TrueNAS SCALE { #truenas-scale }

CashPilot є в train **community** TrueNAS. Відкрийте Apps, потім Discover Apps,
і знайдіть **CashPilot**.

Визначення застосунку підтримується за адресою
https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot і закріплює
точний дайджест образу. Власні боти TrueNAS переводять його на нові випуски, тому він може
відставати на кілька випусків від найновішого CashPilot.

### Umbrel { #umbrel }

Додайте спільнотний магазин застосунків GeiserX в umbrelOS: відкрийте App Store, натисніть
меню **⋯**, виберіть **Community App Stores** і вставте
https://github.com/GeiserX/umbrel-app-store

Потім встановіть CashPilot з цього магазину. Він встановлює лише панель,
через шлюз застосунків Umbrel. Під час першого відкриття використайте пароль, який
Umbrel показує як токен налаштування CashPilot. Потім виберіть власний пароль для облікового запису
власника CashPilot. Щоб запускати застосунки для заробітку, під’єднайте на сторінці Парку воркер на окремій машині з Linux
або віртуальній машині.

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

## Підготовлено, ще не подано { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

Пакет готовий у
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
— але його ще немає в магазині застосунків Runtipi. Щоб користуватися ним уже зараз, додайте магазин
застосунків GeiserX у Runtipi, у розділі **Settings**, **App stores**:
https://github.com/GeiserX/runtipi-appstore

Його застосунок CashPilot встановлює той самий проксі сокета. Він зберігає назви сервісів
і папки даних своїх старіших версій, тож оновлення замінює їх на місці.

## Інші системи { #other-systems }

Для будь-якої іншої системи використовуйте `docker-compose.yml` з репозиторію, як описано в розділі
[Перші кроки](getting-started.md).
