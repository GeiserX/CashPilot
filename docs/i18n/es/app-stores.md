---
source_hash: 66d4fbfd102f
---
# Tiendas de apps { #app-stores }

Puedes instalar CashPilotClub desde la tienda de apps de varios sistemas para servidores domésticos.
Los paquetes con un trabajador local instalan el panel (`drumsergio/cashpilot`) y el worker
(`drumsergio/cashpilot-worker`), que arranca y detiene los contenedores
de los servicios. Las plantillas de Unraid y los paquetes de CasaOS y Runtipi instalan además
el proxy del socket de Docker de `docker-compose.yml`, así que su worker
nunca tiene el socket de Docker directo. La app de TrueNAS y
el paquete del pull request abierto en la tienda de apps de CasaOS siguen montando el socket
de Docker directamente en el worker.

Uses la tienda que uses, mantén el panel en tu LAN o tu VPN. Puede dar órdenes
al worker, y el worker controla Docker en el host. Cuando el propio worker tiene
el socket, eso equivale a root en el host.

## Disponible hoy { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Unraid necesita una licencia. Si aún no tienes una, puedes comprarla con nuestro [enlace de referido](https://unraid.net/pricing?via=b4de8c). Enlace de referido: CashPilotClub gana el 10 % de la licencia, sin coste extra para ti.

Busca **CashPilotClub** en la pestaña Apps e instala tres plantillas:
`cashpilot` (el panel), `cashpilot-socket-proxy` y `cashpilot-worker`.

1. Instala `cashpilot-socket-proxy` (`drumsergio/cashpilot-socket-proxy`). Es el único contenedor que monta `/var/run/docker.sock`, en solo lectura, no tiene red y trae la política de sockguard y su digest integrados en la imagen.
2. Instala `cashpilot` y después `cashpilot-worker`. Pon el mismo `CASHPILOT_API_KEY` en los dos. El worker y el proxy comparten la carpeta del host `/var/run/cashpilot-docker`, donde el proxy sirve el socket filtrado y escribe `policy.digest`.

El worker pone por defecto una barrera entre sus apps de ingresos y tu LAN (**LAN isolation** está en
`auto`). Pon **Settings**, **Docker**, **Preserve user defined networks** en
**Yes**, o las apps de ingresos seguirán caídas después de cada reinicio hasta que el worker las
vuelva a mover.

Una instalación anterior al proxy mantiene su worker en el socket directo, porque
Community Applications nunca cambia un contenedor ya instalado. Para moverlo:

1. Detén `cashpilot-worker`.
2. Etiqueta lo que creó el worker antiguo, para que el worker pueda seguir gestionándolo detrás
   del proxy. Esto se ejecuta una vez con el socket directo y termina:

   Este paso usa el migrador de 3.x, así que usa la etiqueta `3` del trabajador (la última versión 3.x). Las imágenes 4.x del trabajador no lo incluyen.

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

1. Detén `cashpilot-worker`.
2. Edita `cashpilot-socket-proxy`, pon **Repository** (`drumsergio/cashpilot-socket-proxy:X.Y.Z`) en la versión de destino y pulsa **Apply**. Si vienes de 3.x, vacía también **Post Arguments** (`serve --config /config/sockguard.yaml`) y quita la ruta `/config` **Policy**, que ya no se usa. Los pasos están en UPGRADING.md: https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#unraid-saved-cashpilot-socket-proxy-template
3. Edita `cashpilot-worker`, pon **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) en la misma versión y pulsa **Apply**.
4. Pon el **Repository** del panel (`drumsergio/cashpilot:X.Y.Z`) en la misma versión y pulsa **Apply**.

### TrueNAS SCALE { #truenas-scale }

CashPilotClub está en el train **community** de TrueNAS. Abre Apps, después Discover Apps,
y busca **CashPilotClub**.

La definición de la app se mantiene en
https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot y fija
un digest de imagen exacto. Los propios bots de TrueNAS la mueven a las versiones nuevas, así que puede
ir unas cuantas versiones por detrás del CashPilotClub más reciente.

## En espera de revisión { #waiting-for-review }

### CasaOS { #casaos }

Hay un pull request abierto en la tienda de apps de CasaOS:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

Hasta que se fusione, instálalo como app personalizada: en CasaOS elige App Store,
después Custom Install, después Import, y pega el contenido de
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

Necesita CasaOS 0.4.5 o posterior: desde esa versión, su gestor de apps se basa en
Docker Compose 2.23, que lee del archivo la política del proxy del socket.
Las versiones anteriores la descartan, y entonces el worker no puede llegar a Docker.

Ese archivo fija una versión exacta. Antes de importarlo, pon las dos etiquetas de imagen
(`drumsergio/cashpilot` y `drumsergio/cashpilot-worker`) en la versión más reciente
de https://github.com/GeiserX/CashPilot/releases. La política del proxy
del archivo sigue a `main`; si la página de estado del worker dice que su política está
desactualizada, vuelve a importar el archivo.

### Umbrel { #umbrel }

https://github.com/getumbrel/umbrel-apps/pull/6469

El paquete de CashPilotClub para Umbrel instala el panel a través de la pasarela de aplicaciones de Umbrel. Al abrirlo por primera vez, usa la contraseña que muestra Umbrel como token de configuración de CashPilotClub. Elige tu propia contraseña de propietario de CashPilotClub. Para ejecutar servicios, conecta desde la página Flota un trabajador en otro equipo Linux o en una máquina virtual.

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
