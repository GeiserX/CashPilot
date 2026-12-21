---
source_hash: 66d4fbfd102f
---
# Магазины приложений { #app-stores }

CashPilotClub можно установить из магазина приложений нескольких систем для домашних серверов.
Пакеты с локальным воркером устанавливают панель (`drumsergio/cashpilot`) и воркер
(`drumsergio/cashpilot-worker`), который запускает и останавливает контейнеры
сервисов. Шаблоны Unraid и пакеты CasaOS и Runtipi также
устанавливают прокси сокета Docker из `docker-compose.yml`, поэтому их воркер
никогда не держит сам сокет Docker. Приложение TrueNAS и
пакет в открытом pull request в магазин приложений CasaOS по-прежнему монтируют сокет
Docker прямо в воркер.

Каким бы магазином вы ни пользовались, держите панель в своей LAN или VPN. Она может отдавать команды
воркеру, а воркер управляет Docker на хосте. Там, где воркер сам держит
сокет, это root на хосте.

## Уже опубликовано { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Для Unraid нужна лицензия. Если у вас её ещё нет, вы можете купить её по нашей [реферальной ссылке](https://unraid.net/pricing?via=b4de8c). Реферальная ссылка: CashPilotClub получает 10% стоимости лицензии, без дополнительных затрат для вас.

Найдите **CashPilotClub** на вкладке Apps и установите три шаблона:
`cashpilot` (панель), `cashpilot-socket-proxy` и `cashpilot-worker`.

1. Установите `cashpilot-socket-proxy` (`drumsergio/cashpilot-socket-proxy`). Это единственный контейнер, который монтирует `/var/run/docker.sock`, только для чтения. У него нет сети, а политика sockguard и её дайджест встроены в образ.
2. Установите `cashpilot`, затем `cashpilot-worker`. Задайте одинаковый `CASHPILOT_API_KEY` в обоих. Worker и прокси используют общую папку хоста `/var/run/cashpilot-docker`, где прокси отдаёт отфильтрованный сокет и пишет `policy.digest`.

По умолчанию воркер отгораживает свои приложения для заработка барьером от вашей LAN (**LAN isolation** имеет значение
`auto`). Установите **Settings**, **Docker**, **Preserve user defined networks** в
**Yes**, иначе после каждой перезагрузки приложения для заработка остаются остановленными, пока воркер не вернёт
их обратно.

Установка, сделанная до появления прокси, оставляет свой воркер на самом сокете, потому что
Community Applications никогда не изменяет установленный контейнер. Чтобы перевести её:

1. Остановите `cashpilot-worker`.
2. Пометьте метками то, что создал старый воркер, чтобы воркер мог по-прежнему управлять этим за
   прокси. Эта команда выполняется один раз с самим сокетом и завершается:

   Этот шаг запускает инструмент миграции из 3.x, поэтому использует тег воркера `3` (последний выпуск 3.x). В образах воркера 4.x его нет.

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

Шаблоны в https://github.com/GeiserX/CashPilot/tree/main/unraid закрепляют панель, прокси сокета и worker на точном релизе. Установленные контейнеры сохраняют свои теги образов. Чтобы обновиться:

1. Остановите `cashpilot-worker`.
2. Измените `cashpilot-socket-proxy`, задайте в **Repository** (`drumsergio/cashpilot-socket-proxy:X.Y.Z`) целевую версию и нажмите **Apply**. Если вы обновляетесь с 3.x, также очистите **Post Arguments** (`serve --config /config/sockguard.yaml`) и удалите неиспользуемый путь `/config` **Policy**. Шаги описаны в UPGRADING.md: https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#unraid-saved-cashpilot-socket-proxy-template
3. Измените `cashpilot-worker`, задайте в **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) ту же версию и нажмите **Apply**.
4. Задайте в **Repository** панели (`drumsergio/cashpilot:X.Y.Z`) ту же версию и нажмите **Apply**.

### TrueNAS SCALE { #truenas-scale }

CashPilotClub есть в train **community** TrueNAS. Откройте Apps, затем Discover Apps,
и найдите **CashPilotClub**.

Определение приложения поддерживается в
https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot и закрепляет
точный digest образа. Собственные боты TrueNAS переводят его на новые выпуски, поэтому оно может
отставать от новейшего CashPilotClub на несколько выпусков.

## Ожидает проверки { #waiting-for-review }

### CasaOS { #casaos }

Pull request в магазин приложений CasaOS открыт:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

Пока его не слили, устанавливайте как собственное приложение: в CasaOS выберите App Store,
затем Custom Install, затем Import, и вставьте содержимое
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

Нужна CasaOS 0.4.5 или новее: начиная с этого выпуска её менеджер приложений построен на
Docker Compose 2.23, который читает политику прокси сокета из файла.
Более старые версии отбрасывают её, и тогда воркер не может достучаться до Docker.

Этот файл закрепляет точный выпуск. Перед импортом задайте оба тега образов
(`drumsergio/cashpilot` и `drumsergio/cashpilot-worker`) равными новейшему
выпуску с https://github.com/GeiserX/CashPilot/releases. Политика прокси
в файле следует за `main`; если страница состояния воркера сообщает, что его политика
устарела, импортируйте файл снова.

### Umbrel { #umbrel }

https://github.com/getumbrel/umbrel-apps/pull/6469

Пакет CashPilotClub для Umbrel устанавливает панель через шлюз приложений Umbrel. При первом запуске используйте пароль, показанный Umbrel, как токен настройки CashPilotClub. Выберите свой пароль владельца CashPilotClub. Для запуска сервисов подключите на странице парка воркер на отдельном компьютере с Linux или виртуальной машине.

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
