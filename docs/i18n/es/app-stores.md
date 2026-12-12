---
source_hash: 07950ab5fb39
---
# Tiendas de apps { #app-stores }

Puedes instalar CashPilot desde la tienda de apps de varios sistemas para servidores domésticos.
Los paquetes con un worker local instalan el panel (`drumsergio/cashpilot`) y el worker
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

Busca **CashPilot** en la pestaña Apps e instala tres plantillas:
`cashpilot` (el panel), `cashpilot-socket-proxy` y `cashpilot-worker`.

Deja la carpeta **Policy** del proxy en su valor predeterminado,
`/mnt/user/appdata/cashpilot-socket-proxy`. Los comandos de abajo, la descripción
de la plantilla y los pasos de actualización del worker usan todos esa carpeta. En otra carpeta,
el proxy no encuentra ninguna política y no sirve ningún socket.

1. Escribe la política del proxy desde la terminal de Unraid. El comando está en la
   descripción de la plantilla `cashpilot-socket-proxy`. Escribe
   `/mnt/user/appdata/cashpilot-socket-proxy/sockguard.yaml.new` a partir de la
   imagen del worker y muestra la huella de la política. Si el comando falla,
   detente aquí. Cuando termine bien, mueve el archivo a su sitio.

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```
2. Instala `cashpilot-socket-proxy`. Es el único contenedor que monta
   `/var/run/docker.sock`, en solo lectura, y no tiene red.
3. Instala `cashpilot` y después `cashpilot-worker`. Pon la misma
   `CASHPILOT_API_KEY` en los dos, y pon la huella en el campo
   **Proxy policy fingerprint** del worker. El worker y el proxy comparten la carpeta
   del host `/var/run/cashpilot-docker`, donde el proxy sirve el socket
   filtrado.

El worker pone por defecto una barrera entre sus apps de ingresos y tu LAN (**LAN isolation** está en
`auto`). Pon **Settings**, **Docker**, **Preserve user defined networks** en
**Yes**, o las apps de ingresos seguirán caídas después de cada reinicio hasta que el worker las
vuelva a mover.

Una instalación anterior al proxy mantiene su worker en el socket directo, porque
Community Applications nunca cambia un contenedor ya instalado. Para moverlo:

1. Detén `cashpilot-worker`.
2. Etiqueta lo que creó el worker antiguo, para que el worker pueda seguir gestionándolo detrás
   del proxy. Esto se ejecuta una vez con el socket directo y termina:

   Sustituye `X.Y.Z` por la versión que aparece en la plantilla actual del worker.

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:X.Y.Z -m app.owner_migrate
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
4. Edita `cashpilot-worker`: quita la ruta **Docker Socket** y añade la
   ruta **Filtered socket**, `DOCKER_HOST`, la huella y el parámetro extra
   `--label cashpilot.deployed-by=worker` de la plantilla
   actual. O quita el contenedor y vuelve a instalar la plantilla con la
   misma carpeta **Data**.
   Configura **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) con la misma versión `X.Y.Z` que usaste para la política.
   Configura **Repository** del panel con `drumsergio/cashpilot:X.Y.Z`.

Las plantillas de https://github.com/GeiserX/CashPilot/tree/main/unraid fijan una versión exacta para el panel y el worker. Los contenedores instalados conservan sus etiquetas de imagen. Para actualizar, detén primero el worker y busca el comando de política para la versión de destino en la plantilla actual del proxy.

1. Vuelve a ejecutar el comando de la política. Elimina cualquier candidato de una ejecución anterior
   antes de escribir uno nuevo. Si el comando falla, detente aquí.
2. Compara los dos archivos y lee qué cambia:

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && diff 'sockguard.yaml' 'sockguard.yaml.new'
   ```

3. Después de revisar el diff, ejecuta este comando por separado para mover el archivo nuevo
   a su sitio.

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```

   Después de activar la política, reinicia `cashpilot-socket-proxy`. En una sola edición del worker, configura **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) con la versión de destino y **Proxy policy fingerprint** con la nueva huella. Configura **Repository** (`drumsergio/cashpilot:X.Y.Z`) del panel con la misma versión.

### TrueNAS SCALE { #truenas-scale }

CashPilot está en el train **community** de TrueNAS. Abre Apps, después Discover Apps,
y busca **CashPilot**.

La definición de la app se mantiene en
https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot y fija
un digest de imagen exacto. Los propios bots de TrueNAS la mueven a las versiones nuevas, así que puede
ir unas cuantas versiones por detrás del CashPilot más reciente.

### Umbrel { #umbrel }

Añade la tienda de apps comunitaria de GeiserX en umbrelOS: abre la App Store, haz clic en
el menú **⋯**, selecciona **Community App Stores** y pega
https://github.com/GeiserX/umbrel-app-store

Después instala CashPilot desde esa tienda. Instala solo el panel,
a través de la pasarela de aplicaciones de Umbrel. Al abrirlo por primera vez, usa la contraseña que
muestra Umbrel como token de configuración de CashPilot. Después elige tu propia contraseña de
propietario de CashPilot. Para ejecutar apps de ingresos, conecta desde la página Flota un worker
en otro equipo Linux o en una máquina virtual.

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

## Preparado, aún no enviado { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

El paquete está listo en
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
pero todavía no está en la tienda de apps de Runtipi. Para usarlo ya, añade la tienda de apps
de GeiserX en Runtipi, en **Settings**, **App stores**:
https://github.com/GeiserX/runtipi-appstore

Su app de CashPilot instala el mismo proxy del socket. Conserva los nombres de servicio
y las carpetas de datos de sus versiones anteriores, así que una actualización los reemplaza en su sitio.

## Otros sistemas { #other-systems }

Para cualquier otro sistema, usa `docker-compose.yml` del repositorio, como en
[Primeros pasos](getting-started.md).
