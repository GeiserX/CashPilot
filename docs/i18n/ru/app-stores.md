---
source_hash: 0aca8b8904ef
---
# Магазины приложений { #app-stores }

CashPilotClub можно установить из магазина приложений нескольких систем для домашних серверов.
Пакеты с локальным воркером устанавливают панель (`drumsergio/cashpilot`) и воркер
(`drumsergio/cashpilot-worker`), который запускает и останавливает контейнеры
сервисов. Шаблоны Unraid, приложение Umbrel и пакеты CasaOS и Runtipi также
устанавливают прокси сокета Docker из `docker-compose.yml`, поэтому их воркер
никогда не держит сам сокет Docker. Приложение TrueNAS, пакет в Cosmos и
пакет в открытом pull request в магазин приложений CasaOS по-прежнему монтируют сокет
Docker прямо в воркер.

Каким бы магазином вы ни пользовались, держите панель в своей LAN или VPN. Она может отдавать команды
воркеру, а воркер управляет Docker на хосте. Там, где воркер сам держит
сокет, это root на хосте.

## Уже опубликовано { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Для Unraid нужна лицензия. Если у вас её ещё нет, вы можете купить её по нашей [реферальной ссылке](https://unraid.net/pricing?via=b4de8c). Реферальная ссылка: CashPilotClub может получить комиссию без дополнительных затрат для вас.

Найдите **CashPilot** на вкладке Apps и установите три шаблона:
`cashpilot` (панель), `cashpilot-socket-proxy` и `cashpilot-worker`.

1. Установите `cashpilot-socket-proxy` (`drumsergio/cashpilot-socket-proxy`). Это единственный контейнер, который монтирует `/var/run/docker.sock`, только для чтения. У него нет сети, а политика sockguard и её дайджест встроены в образ.
2. Установите `cashpilot`, затем `cashpilot-worker`. Задайте одинаковый `CASHPILOT_API_KEY` в обоих. Воркер и прокси используют общую папку хоста `/var/run/cashpilot-docker`, где прокси отдаёт отфильтрованный сокет и пишет `policy.digest`.

При новой установке воркер по умолчанию отгораживает свои приложения для заработка барьером от вашей LAN (**LAN isolation** имеет значение
`auto`). Установите **Settings**, **Docker**, **Preserve user defined networks** в
**Yes**, иначе после каждой перезагрузки приложения для заработка остаются остановленными, пока воркер не вернёт
их обратно.

Установка, сделанная до появления прокси, оставляет свой воркер на самом сокете, потому что
Community Applications никогда не изменяет установленный контейнер. Чтобы перевести её:

1. Остановите `cashpilot-worker`.
2. Пометьте метками то, что создал старый воркер, чтобы воркер мог по-прежнему управлять этим за
   прокси. Эта команда выполняется один раз с самим сокетом и завершается:

   В этом примере для миграции перед обновлением используется воркер 3.x.
   Воркер 4.0 тоже выполняет эту миграцию. Его команда `python -m app.owner_migrate`
   вызывает `cashpilot migrate-owners`.

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:3 -m app.owner_migrate
   ```

   Она сохраняет копию каждого тома, который переносит, под именем `<volume>-pre-isolation`.
   Проверьте, что она выполнилась успешно: `echo $?` сразу после неё должна вывести `0`. Если
   выводится что-то другое, прочитайте вывод команды, устраните причину и запустите
   ту же команду снова. Каждый шаг записывается в папку `cashpilot-migrate`,
   поэтому повторный запуск завершит то, что начал неудачный. Не устанавливайте
   прокси, пока команда не завершится с кодом `0`.

   Затем прочитайте последнюю строку её вывода. *Migration complete* означает, что
   воркер может управлять всем за прокси. *Migration done, with N
   thing(s) left as they were* означает, что команда нашла то, что не смогла
   перенести, например том или сеть, которые также использует контейнер, развёрнутый
   не воркером. Строки над ней называют каждый такой объект и команду, которая
   его освобождает. Выполните эти команды и миграцию снова, пока последняя строка
   не будет *Migration complete*. Объект, оставленный как был, продолжает работать, но
   воркер не может управлять им за прокси.
3. Установите `cashpilot-socket-proxy`, как описано выше.
4. Измените `cashpilot-worker`: удалите путь **Docker Socket** и добавьте из текущего шаблона путь **Filtered socket**, `DOCKER_HOST` и дополнительный параметр `--label cashpilot.deployed-by=worker`. Или удалите контейнер и установите шаблон заново с той же папкой **Data**. Задайте в **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) ту же версию `X.Y.Z`, что и у прокси. Задайте **Repository** панели `drumsergio/cashpilot:X.Y.Z`.

Шаблоны в https://github.com/GeiserX/CashPilot/tree/main/unraid закрепляют панель, прокси сокета и воркер на точном релизе. Установленные контейнеры сохраняют свои теги образов. Чтобы обновиться:

1. Сначала сделайте резервную копию. Следуйте разделу [Сделайте резервную копию, прежде чем что-либо менять](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#back-up-before-changing-anything). Автоматическая резервная копия лежит на том же диске, что и данные, поэтому она не заменяет эту. В Unraid контейнер панели называется `cashpilot`: там, где в команде резервного копирования указано `cashpilot-ui`, пишите `cashpilot`. Там, где в шаге используется `docker compose stop`, вместо этого остановите контейнеры на странице **Docker**.
2. Остановите `cashpilot-worker`.
3. Задайте в **Repository** панели (`drumsergio/cashpilot:X.Y.Z`) целевую версию и нажмите **Apply**.
4. Измените `cashpilot-socket-proxy`, задайте в **Repository** (`drumsergio/cashpilot-socket-proxy:X.Y.Z`) целевую версию и нажмите **Apply**. (Если вы обновляетесь с 3.x, также очистите **Post Arguments** `serve --config /config/sockguard.yaml` и удалите неиспользуемый путь `/config` **Policy**; см. `UPGRADING.md`.)
5. Измените `cashpilot-worker`, задайте в **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) ту же версию и нажмите **Apply**.
6. Если у вас есть воркеры на других хостах, при резервном копировании вы остановили и их. Обновите их и запустите снова: [Обновление каждого воркера и его прокси сокета](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#upgrade-each-worker-and-its-socket-proxy).

### TrueNAS SCALE { #truenas-scale }

CashPilotClub есть в train **community** TrueNAS. Откройте Apps, затем Discover Apps,
и найдите **CashPilot**.

Определение приложения поддерживается в
[truenas/apps](https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot) и закрепляет
точный digest образа. Собственные боты TrueNAS переводят его на новые выпуски, поэтому оно может
отставать от новейшего CashPilotClub на несколько выпусков.

Сейчас его воркер монтирует сокет Docker напрямую, без прокси сокета. В каталоге
TrueNAS отклонили прокси для одного этого приложения
([truenas/apps#6861](https://github.com/truenas/apps/pull/6861)): там хотят единую схему прокси сокета
для всех приложений каталога, которые используют сокет Docker. Пока её нет,
устанавливайте через Docker Compose, если вам нужен прокси
([Начало работы](getting-started.md)).

### Cosmos { #cosmos }

CashPilotClub есть в магазине Cosmos ServApps под именем **CashPilot**.
Пакет находится в собственном репозитории магазина,
[cosmos-servapps-official](https://github.com/azukaar/cosmos-servapps-official/tree/master/servapps/CashPilot),
и сейчас отстаёт от других наших вариантов установки:

- Он запускает `drumsergio/cashpilot:latest` и `drumsergio/cashpilot-worker:latest`,
  поэтому при установке вы получаете ту сборку, на которую эти теги указывают в этот момент.
- Он монтирует `/var/run/docker.sock` прямо в воркер, без прокси
  сокета. Там у воркера есть root на хосте.

Pull request, который добавляет прокси сокета и закрепляет теги образов, ожидает
проверки ([cosmos-servapps-official#357](https://github.com/azukaar/cosmos-servapps-official/pull/357)).
Пока его не слили, устанавливайте через Docker Compose
([Начало работы](getting-started.md)).

### Umbrel { #umbrel }

Добавьте магазин приложений сообщества GeiserX в umbrelOS: откройте App Store, нажмите
меню **⋯**, выберите **Community App Stores** и вставьте
https://github.com/GeiserX/umbrel-app-store

Затем установите CashPilotClub из этого магазина. Он устанавливает панель, прокси сокета
Docker и воркер с именем `umbrel`, поэтому вы можете разворачивать приложения для заработка
на самом Umbrel. Только прокси монтирует сокет Docker из umbrelOS, только для чтения, а
приложения для заработка отгорожены барьером от вашей LAN и от Umbrel. Umbrel обновляет
воркер вместе с приложением. Воркеры на других машинах можно подключить на
странице парка.

При первом запуске используйте пароль, показанный Umbrel, как токен настройки
CashPilotClub. Затем выберите свой пароль владельца CashPilotClub.

Прежде чем удалять приложение CashPilotClub, удалите из панели каждое приложение для заработка.
umbrelOS удаляет приложение без шага, на котором можно было бы удалить приложения для заработка, поэтому
они продолжали бы работать без воркера, который поддерживает их барьер.
[Полное удаление CashPilotClub](uninstall.md#umbrel) убирает все оставшиеся.

## Ожидает проверки { #waiting-for-review }

### CasaOS { #casaos }

Pull request в магазин приложений CasaOS открыт:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

Пока его не слили, устанавливайте как собственное приложение: в CasaOS выберите App Store,
затем Custom Install, затем Import, и вставьте содержимое
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

Используйте CasaOS 0.4.5 или новее.

Этот файл закрепляет панель, прокси сокета и воркер на одном и том же точном
выпуске. Держите все три тега одинаковыми. Образ прокси содержит политику
для этого воркера.

## Подготовлено, но ещё не отправлено { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

Пакет готов в
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
но его ещё нет в магазине приложений Runtipi. Чтобы пользоваться им уже сейчас, добавьте магазин
приложений GeiserX в Runtipi, в разделе **Settings**, **App stores**:
https://github.com/GeiserX/runtipi-appstore

Его приложение CashPilotClub устанавливает тот же прокси сокета. Оно сохраняет имена сервисов
и папки данных своих старых версий, поэтому обновление заменяет их на месте.

## Другие системы { #other-systems }

Для любой другой системы используйте `docker-compose.yml` из репозитория, как описано в
[Начале работы](getting-started.md).
