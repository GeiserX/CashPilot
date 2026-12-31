---
source_hash: 0aca8b8904ef
---
# Tiendas de apps { #app-stores }

Puedes instalar CashPilotClub desde la tienda de apps de varios sistemas para servidores domésticos.
Los paquetes con un worker local instalan el panel (`drumsergio/cashpilot`) y el worker
(`drumsergio/cashpilot-worker`), que arranca y detiene los contenedores
de los servicios. Las plantillas de Unraid, la app de Umbrel y los paquetes de CasaOS y Runtipi instalan además
el proxy del socket de Docker de `docker-compose.yml`, así que su worker
nunca tiene el socket de Docker directo. La app de TrueNAS, la ficha de Cosmos y
el paquete del pull request abierto en la tienda de apps de CasaOS siguen montando el socket
de Docker directamente en el worker.

Uses la tienda que uses, mantén el panel en tu LAN o tu VPN. Puede dar órdenes
al worker, y el worker controla Docker en el host. Cuando el propio worker tiene
el socket, eso equivale a root en el host.

## Disponible hoy { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Unraid necesita una licencia. Si aún no tienes una, puedes comprarla con nuestro [enlace de referido](https://unraid.net/pricing?via=b4de8c). Enlace de referido: CashPilotClub puede recibir una comisión sin coste adicional para ti.

Busca **CashPilot** en la pestaña Apps e instala tres plantillas:
`cashpilot` (el panel), `cashpilot-socket-proxy` y `cashpilot-worker`.

1. Instala `cashpilot-socket-proxy` (`drumsergio/cashpilot-socket-proxy`). Es el único contenedor que monta `/var/run/docker.sock`, en solo lectura, no tiene red y trae la política de sockguard y su digest integrados en la imagen.
2. Instala `cashpilot` y después `cashpilot-worker`. Pon el mismo `CASHPILOT_API_KEY` en los dos. El worker y el proxy comparten la carpeta del host `/var/run/cashpilot-docker`, donde el proxy sirve el socket filtrado y escribe `policy.digest`.

En una instalación nueva, el worker pone por defecto una barrera entre sus apps de ingresos y tu LAN (**LAN isolation** está en
`auto`). Pon **Settings**, **Docker**, **Preserve user defined networks** en
**Yes**, o las apps de ingresos seguirán caídas después de cada reinicio hasta que el worker las
vuelva a mover.

Una instalación anterior al proxy mantiene su worker en el socket directo, porque
Community Applications nunca cambia un contenedor ya instalado. Para moverlo:

1. Detén `cashpilot-worker`.
2. Etiqueta lo que creó el worker antiguo, para que el worker pueda seguir gestionándolo detrás
   del proxy. Esto se ejecuta una vez con el socket directo y termina:

   Este ejemplo usa el worker 3.x para la migración previa a la actualización.
   El worker 4.0 también ejecuta esta migración. Su comando `python -m app.owner_migrate`
   llama a `cashpilot migrate-owners`.

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:3 -m app.owner_migrate
   ```

   Guarda una copia de cada volumen que mueve como `<volume>-pre-isolation`.
   Comprueba que ha terminado bien: `echo $?` justo después debe mostrar `0`. Si
   muestra otra cosa, lee la salida del comando, corrige la causa y vuelve a ejecutar el
   mismo comando. Cada paso queda registrado en la carpeta `cashpilot-migrate`,
   así que una nueva ejecución termina lo que empezó la ejecución fallida. No instales
   el proxy hasta que el comando termine con `0`.

   Después lee la última línea de su salida. *Migration complete* significa que el
   worker puede gestionarlo todo detrás del proxy. *Migration done, with N
   thing(s) left as they were* significa que el comando encontró algo que no pudo
   mover, como un volumen o una red que también usa un contenedor que el worker no
   desplegó. Las líneas de encima nombran cada uno y el comando que lo
   libera. Ejecuta esos comandos y de nuevo la migración, hasta que la última línea
   diga *Migration complete*. Lo que dejes como estaba sigue funcionando, pero
   el worker no puede gestionarlo detrás del proxy.
3. Instala `cashpilot-socket-proxy` como se indica arriba.
4. Edita `cashpilot-worker`: quita la ruta **Docker Socket** y añade, desde la plantilla actual, la ruta **Filtered socket**, `DOCKER_HOST` y el parámetro extra `--label cashpilot.deployed-by=worker`. O elimina el contenedor e instala la plantilla de nuevo con la misma carpeta **Data**. Pon **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) en la misma versión `X.Y.Z` que el proxy. Pon el **Repository** del panel en `drumsergio/cashpilot:X.Y.Z`.

Las plantillas de https://github.com/GeiserX/CashPilot/tree/main/unraid fijan el panel, el proxy del socket y el worker a una versión exacta. Los contenedores instalados conservan sus etiquetas de imagen guardadas. Para actualizar:

1. Haz primero una copia de seguridad. Sigue [Haz una copia de seguridad antes de cambiar nada](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#back-up-before-changing-anything). La copia de seguridad automática está en el mismo disco que los datos, así que no sustituye a esta. En Unraid, el contenedor del panel se llama `cashpilot`: donde un comando de copia de seguridad diga `cashpilot-ui`, escribe `cashpilot`. Donde un paso use `docker compose stop`, detén en su lugar los contenedores desde la página **Docker**.
2. Detén `cashpilot-worker`.
3. Pon el **Repository** del panel (`drumsergio/cashpilot:X.Y.Z`) en la versión de destino y pulsa **Apply**.
4. Edita `cashpilot-socket-proxy`, pon **Repository** (`drumsergio/cashpilot-socket-proxy:X.Y.Z`) en la versión de destino y pulsa **Apply**. (Si vienes de 3.x, vacía también **Post Arguments** `serve --config /config/sockguard.yaml` y quita la ruta `/config` **Policy**, que ya no se usa; consulta `UPGRADING.md`.)
5. Edita `cashpilot-worker`, pon **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) en la misma versión y pulsa **Apply**.
6. Si tienes workers en otros equipos, la copia de seguridad también los detuvo. Actualízalos y vuelve a iniciarlos: [Actualizar cada worker y su proxy de socket](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#upgrade-each-worker-and-its-socket-proxy).

### TrueNAS SCALE { #truenas-scale }

CashPilotClub está en el train **community** de TrueNAS. Abre Apps, después Discover Apps,
y busca **CashPilot**.

La definición de la app se mantiene en
[truenas/apps](https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot) y fija
un digest de imagen exacto. Los propios bots de TrueNAS la mueven a las versiones nuevas, así que puede
ir unas cuantas versiones por detrás del CashPilotClub más reciente.

Hoy su worker monta el socket de Docker directamente, sin proxy del socket. El
catálogo de TrueNAS rechazó un proxy solo para esta app
([truenas/apps#6861](https://github.com/truenas/apps/pull/6861)): quiere un único diseño de proxy del socket
para todas las apps del catálogo que usan el socket de Docker. Hasta que exista,
instala con Docker Compose si quieres el proxy
([Primeros pasos](getting-started.md)).

### Cosmos { #cosmos }

CashPilotClub está en el market de ServApps de Cosmos con el nombre **CashPilot**.
La ficha está en el repositorio del propio market, en
[cosmos-servapps-official](https://github.com/azukaar/cosmos-servapps-official/tree/master/servapps/CashPilot),
y hoy va por detrás de nuestras otras instalaciones:

- Ejecuta `drumsergio/cashpilot:latest` y `drumsergio/cashpilot-worker:latest`,
  así que una instalación recibe la compilación a la que apunten esas etiquetas en ese momento.
- Monta `/var/run/docker.sock` directamente en el worker, sin proxy del
  socket. Ahí el worker tiene root en el host.

Un pull request que añade el proxy del socket y fija las etiquetas de imagen está a la espera
de revisión ([cosmos-servapps-official#357](https://github.com/azukaar/cosmos-servapps-official/pull/357)).
Hasta que se fusione, instala con Docker Compose
en su lugar ([Primeros pasos](getting-started.md)).

### Umbrel { #umbrel }

Añade la tienda de apps comunitaria de GeiserX en umbrelOS: abre la App Store, haz clic en
el menú **⋯**, selecciona **Community App Stores** y pega
https://github.com/GeiserX/umbrel-app-store

Después instala CashPilotClub desde esa tienda. Instala el panel, el proxy del socket
de Docker y un worker llamado `umbrel`, así que puedes desplegar apps de ingresos en el
propio Umbrel. Solo el proxy monta el socket de Docker de umbrelOS, en solo lectura, y
una barrera impide que las apps de ingresos lleguen a tu LAN y al Umbrel. Umbrel actualiza el
worker junto con la app. Los workers de otros equipos pueden unirse desde la
página Flota.

Al abrirlo por primera vez, usa la contraseña que muestra Umbrel como token de configuración
de CashPilotClub. Después elige tu propia contraseña de propietario de CashPilotClub.

Antes de desinstalar la app, elimina cada app de ingresos desde el panel.
umbrelOS desinstala una app sin ningún paso que pueda eliminar las apps de ingresos, así que
seguirían en ejecución sin el worker que mantiene su barrera en pie.
[Eliminar CashPilotClub por completo](uninstall.md#umbrel) elimina las que queden.

## En espera de revisión { #waiting-for-review }

### CasaOS { #casaos }

Hay un pull request abierto en la tienda de apps de CasaOS:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

Hasta que se fusione, instálalo como app personalizada: en CasaOS elige App Store,
después Custom Install, después Import, y pega el contenido de
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

Usa CasaOS 0.4.5 o posterior.

El archivo fija el panel, el proxy del socket y el worker a la misma versión
exacta. Mantén las tres etiquetas iguales. La imagen del proxy incluye la política
para ese worker.

## Preparado, aún no enviado { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

El paquete está listo en
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
pero todavía no está en la tienda de apps de Runtipi. Para usarlo ya, añade la tienda de apps
de GeiserX en Runtipi, en **Settings**, **App stores**:
https://github.com/GeiserX/runtipi-appstore

Su app de CashPilotClub instala el mismo proxy del socket. Conserva los nombres de servicio
y las carpetas de datos de sus versiones anteriores, así que una actualización los reemplaza en su sitio.

## Otros sistemas { #other-systems }

Para cualquier otro sistema, usa `docker-compose.yml` del repositorio, como en
[Primeros pasos](getting-started.md).
