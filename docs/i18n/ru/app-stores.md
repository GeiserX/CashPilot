---
source_hash: 07950ab5fb39
---
# Магазины приложений { #app-stores }

CashPilot можно установить из магазина приложений нескольких систем для домашних серверов.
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

Найдите **CashPilot** на вкладке Apps и установите три шаблона:
`cashpilot` (панель), `cashpilot-socket-proxy` и `cashpilot-worker`.

Оставьте папку **Policy** прокси со значением по умолчанию,
`/mnt/user/appdata/cashpilot-socket-proxy`. Команды ниже, обзор шаблона
и шаги обновления воркера используют именно эту папку. В другой папке
прокси не найдёт политику и не будет отдавать сокет.

1. Запишите политику прокси из терминала Unraid. Команда есть в обзоре
   шаблона `cashpilot-socket-proxy`. Она записывает
   `/mnt/user/appdata/cashpilot-socket-proxy/sockguard.yaml.new` из
   образа воркера и выводит отпечаток политики. Если команда завершилась ошибкой,
   остановитесь здесь. После её успешного выполнения переместите файл на место.

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```
2. Установите `cashpilot-socket-proxy`. Это единственный контейнер, который монтирует
   `/var/run/docker.sock`, только для чтения, и у него нет сети.
3. Установите `cashpilot`, затем `cashpilot-worker`. Задайте одинаковый
   `CASHPILOT_API_KEY` в обоих и укажите отпечаток в поле воркера
   **Proxy policy fingerprint**. Воркер и прокси совместно используют папку
   хоста `/var/run/cashpilot-docker`, где прокси отдаёт отфильтрованный
   сокет.

По умолчанию воркер отгораживает свои приложения для заработка барьером от вашей LAN (**LAN isolation** имеет значение
`auto`). Установите **Settings**, **Docker**, **Preserve user defined networks** в
**Yes**, иначе после каждой перезагрузки приложения для заработка остаются остановленными, пока воркер не вернёт
их обратно.

Установка, сделанная до появления прокси, оставляет свой воркер на самом сокете, потому что
Community Applications никогда не изменяет установленный контейнер. Чтобы перевести её:

1. Остановите `cashpilot-worker`.
2. Пометьте метками то, что создал старый воркер, чтобы воркер мог по-прежнему управлять этим за
   прокси. Эта команда выполняется один раз с самим сокетом и завершается:

   Замените `X.Y.Z` версией из текущего шаблона воркера.

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:X.Y.Z -m app.owner_migrate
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
4. Отредактируйте `cashpilot-worker`: удалите путь **Docker Socket** и добавьте
   путь **Filtered socket**, `DOCKER_HOST`, отпечаток и дополнительный параметр
   `--label cashpilot.deployed-by=worker` из текущего
   шаблона. Или удалите контейнер и установите шаблон заново с той же
   папкой **Data**.
   В поле **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) укажите ту же версию `X.Y.Z`, что использовалась для политики.
   В поле **Repository** панели укажите `drumsergio/cashpilot:X.Y.Z`.

Шаблоны в https://github.com/GeiserX/CashPilot/tree/main/unraid закрепляют точную версию панели и воркера. Установленные контейнеры сохраняют свои теги образов. Для обновления сначала остановите воркер и возьмите из текущего шаблона прокси команду для политики целевой версии.

1. Снова выполните команду политики. Перед записью нового кандидата она удаляет
   кандидата от предыдущего запуска. Если команда завершилась ошибкой, остановитесь здесь.
2. Сравните два файла и прочитайте, что меняется:

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && diff 'sockguard.yaml' 'sockguard.yaml.new'
   ```

3. Просмотрев diff, отдельно выполните эту команду, чтобы переместить новый файл
   на место.

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```

   После активации политики перезапустите `cashpilot-socket-proxy`. Внесите оба изменения в настройки воркера одновременно. Укажите целевую версию в поле **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) и новый отпечаток в поле **Proxy policy fingerprint**. Укажите ту же версию в поле **Repository** (`drumsergio/cashpilot:X.Y.Z`) панели.

### TrueNAS SCALE { #truenas-scale }

CashPilot есть в train **community** TrueNAS. Откройте Apps, затем Discover Apps,
и найдите **CashPilot**.

Определение приложения поддерживается в
https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot и закрепляет
точный digest образа. Собственные боты TrueNAS переводят его на новые выпуски, поэтому оно может
отставать от новейшего CashPilot на несколько выпусков.

### Umbrel { #umbrel }

Добавьте магазин приложений сообщества GeiserX в umbrelOS: откройте App Store, нажмите
меню **⋯**, выберите **Community App Stores** и вставьте
https://github.com/GeiserX/umbrel-app-store

Затем установите CashPilot из этого магазина. Он устанавливает только панель,
через шлюз приложений Umbrel. При первом запуске используйте пароль, который
Umbrel показывает как токен настройки CashPilot. Затем выберите свой пароль владельца
CashPilot. Для запуска приложений для заработка подключите на странице парка воркер на отдельном компьютере с Linux
или виртуальной машине.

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

## Подготовлено, но ещё не отправлено { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

Пакет готов в
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
но его ещё нет в магазине приложений Runtipi. Чтобы пользоваться им уже сейчас, добавьте магазин
приложений GeiserX в Runtipi, в разделе **Settings**, **App stores**:
https://github.com/GeiserX/runtipi-appstore

Его приложение CashPilot устанавливает тот же прокси сокета. Оно сохраняет имена сервисов
и папки данных своих старых версий, поэтому обновление заменяет их на месте.

## Другие системы { #other-systems }

Для любой другой системы используйте `docker-compose.yml` из репозитория, как описано в
[Начале работы](getting-started.md).
