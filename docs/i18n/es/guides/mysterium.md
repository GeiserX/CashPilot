---
source_hash: d6cbae817f72
---
# MystNodes { #mystnodes }

> **Categoría:** Compartir ancho de banda | **Estado:** Activo
>
> **Sitio web:** [mystnodes.com](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE)
>
> <small>Enlace de referido: el mantenedor de CashPilotClub puede ganar una comisión con él.</small>

## Descripción { #description }

MystNodes (Mysterium Network) es una red descentralizada de VPN y proxy basada en tecnología blockchain. Ganas tokens MYST ejecutando un nodo que proporciona servicios de VPN, proxy y extracción de datos a los usuarios. Necesita las capabilities NET_ADMIN, SETUID y SETGID y un dispositivo TUN, que utiliza dentro de su propio espacio de nombres de red en el bridge con barrera de las apps de ingresos. Incluye una interfaz web integrada para gestionar el nodo. Funciona tanto con conexiones residenciales como de VPS, pero el bono de referido solo se paga por nodos con una IP residencial.

## Estimaciones de ganancias { #earning-estimates }

| Métrica | Valor |
|--------|-------|
| Rango mensual | $0 - $10 (estimación) |
| Por | dispositivo |
| Pago mínimo | 5 MYST |
| Frecuencia de pago | Liquidación on-chain automática cada vez que un nodo tiene 5 MYST sin liquidar |
| Métodos de pago | Cripto |

> Ganancias en tokens MYST. Las IP residenciales generan bastantes más ganancias. WebUI del nodo en el puerto 4449 para su gestión, publicada solo en la máquina donde se ejecuta (127.0.0.1); desde otra máquina, abre primero un túnel SSH (`ssh -L 4449:127.0.0.1:4449 <host>` y después visita `http://127.0.0.1:4449`) o coloca delante un proxy inverso (consulta **Dirección de la WebUI** más abajo). Se aceptan VPS. Importante: después del primer arranque, configura tu cartera beneficiaria (de liquidación) mediante la WebUI o la CLI del nodo para que coincida con tu cuenta de mystnodes.com -- esto vincula las ganancias on-chain con tu panel en la nube.

> **Un nodo por IP pública.** Mysterium aplica estrictamente el límite de un nodo activo por dirección IP pública. Los nodos adicionales en la misma IP aparecen como desconectados y no generan ganancias. No lo ejecutes en un teléfono si ya hay un nodo de Docker en ejecución en la misma red. Usa IP públicas distintas (p. ej., doble WAN o ubicaciones diferentes) para los nodos adicionales. Fleet avisa antes de desplegar un segundo nodo detrás de una dirección que ya tiene uno.

> **Se recomienda redirigir los puertos.** Redirige el rango UDP del nodo para maximizar las ganancias; consulta **Redirección de puertos** más abajo. Sin ella, muchas sesiones de VPN y proxy no consiguen conectarse, lo que reduce los ingresos. El nodo se ejecuta en el bridge con barrera de CashPilotClub o en tu propia red (`CASHPILOT_CONTAINER_NETWORK`), donde tú debes proporcionar las reglas del firewall (consulta [Aislamiento](../isolation.md)), con las capabilities `NET_ADMIN`, `SETUID` y `SETGID`.

## Retirar fondos { #cashing-out }

No hay ningún botón que pulsar. Cada nodo se liquida por sí mismo en Polygon cuando tiene 5 MYST sin liquidar y aproximadamente un 21 % se destina a comisiones (el 20 % de comisión de Hermes más una pequeña comisión de transacción), así que en cada liquidación llegan unos 3.9 MYST a la cartera beneficiaria. La TequilAPI de cada nodo enumera sus liquidaciones en /transactor/settle/history. La cifra «total earnings» (ganancias totales) de MystNodes solo abarca los últimos 30 días; no es ni un saldo ni un total histórico. Los MYST de bonificación del programa de recompensas de MystNodes no se liquidan por sí solos: reclámalos en la página Rewards (Recompensas), en un plazo de 30 días desde su distribución según el centro de ayuda de MystNodes.

## Requisitos { #requirements }

| Requisito | Valor |
|-------------|-------|
| IP residencial | No |
| Ancho de banda mínimo | Ninguno |
| GPU necesaria | No |
| Almacenamiento mínimo | Ninguno |
| Plataformas compatibles | Docker, Windows, Macos, Linux, Android, Browser-Extension |

## Instrucciones de configuración { #setup-instructions }

### 1. Crea una cuenta { #1-create-an-account }

Regístrate en [MystNodes](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE).

<small>Enlace de referido: el mantenedor de CashPilotClub puede ganar una comisión con él.</small>

### 2. Obtén tus credenciales { #2-get-your-credentials }

El nodo en sí no necesita credenciales y sus dos ajustes tienen valores por defecto. CashPilotClub inicia sesión en MystNodes con el correo electrónico y la contraseña de tu cuenta, en **Settings → Earnings collection** (Ajustes → Recolección de ganancias); el saldo y las cifras históricas proceden del propio nodo, que lee el worker.

### 3. Despliega con CashPilotClub { #3-deploy-with-cashpilot }

En la interfaz web de CashPilotClub, abre **Catalog** (Catálogo) y haz clic en **Add** (Añadir) en la fila de **MystNodes**, o haz clic en **+ Add service** (Añadir servicio) en la barra superior y selecciónalo ahí. Ambos campos tienen valores por defecto funcionales, así que puedes hacer clic en **Deploy MystNodes** (Desplegar MystNodes) tal como están.

## Configuración de Docker { #docker-configuration }

- **Imagen:** `mysteriumnetwork/myst`
- **Plataformas:** linux/amd64, linux/arm64, linux/arm/v7

### Variables de entorno { #environment-variables }

| Variable | Valor por defecto | Función |
|---|---|---|
| `UI_ADDRESS` | `127.0.0.1` | Las direcciones del host en las que se publica la WebUI del nodo (puerto 4449). Separadas por comas, sin espacios. |
| `UDP_PORTS` | `23000:23029` | Los puertos UDP que el nodo usa para las sesiones, como `start:end`. Redirige el mismo rango. Mantenlo por debajo de 32768 (consulta *Redirección de puertos*). Para volver al valor por defecto después de cambiarlo, elimina el servicio de esa máquina (su volumen de datos permanece) y vuelve a desplegarlo. |

### Redirección de puertos { #port-forwarding }

Cada sesión intenta primero llegar al nodo directamente por su rango UDP y,
si no puede, recurre a hole punching, algo que muchos compradores no consiguen. El nodo usa
solo el rango de `UDP_PORTS` (por defecto, `23000:23029`), así que redirige exactamente ese
rango. Crea una regla en tu router:

| Campo | Valor |
|---|---|
| Protocolo | UDP |
| Puertos externos | 23000-23029 (tu `UDP_PORTS`) |
| Puertos internos | los mismos, 23000-23029 |
| IP interna | la dirección de la LAN de la máquina que ejecuta el nodo |

Antes de elegir un rango, lee
[Cómo elegir el rango de puertos UDP](../mysterium-fence.md#choosing-the-udp-port-range):
si otro programa ocupa un solo puerto del rango, el nodo no puede arrancar, y un
rango dentro del rango de puertos efímeros de Linux puede ocuparse aleatoriamente. ¿Vas a mover un
nodo desplegado hasta la versión 2.0.6? Sigue
[Mover tu nodo de Mysterium detrás de la barrera](../mysterium-fence.md).

Asigna a esa máquina una dirección fija en la LAN (una reserva de DHCP), o la regla apuntará
al host equivocado después de un cambio de concesión. UPnP no funciona: el nodo está detrás de
la barrera de la LAN, que bloquea el router, así que no puede pedirle una
redirección. Redirige el rango manualmente. La DMZ es el último recurso. La DMZ de un router envía
todo el tráfico entrante restante al host del nodo, lo que puede exponer otros servicios
de esa máquina a internet. Usa la DMZ solo en un host dedicado sin otros
servicios a la escucha o con un firewall del host que bloquee el tráfico entrante fuera
del rango UDP del nodo.

El nodo se ejecuta en el bridge con barrera de CashPilotClub y el worker publica el rango
1:1 en la máquina (`23000/udp` a `23000/udp`, y así sucesivamente), de modo que la redirección en
el router es la misma que cuando el nodo compartía la red del host.

Mantén el rango por debajo de 32768. Los puertos 32768 a 60999 son el rango efímero de Linux: cualquier programa de la máquina (una consulta de DNS, un cliente de juego, un navegador) puede ocupar uno de ellos durante un instante. En la red del host, el nodo simplemente se saltaba un puerto ocupado, pero Docker publica el rango como un todo, así que un solo puerto ocupado impide que el nodo arranque. Después, el worker restaura el nodo anterior e indica qué puerto estaba ocupado.

Cada sesión utiliza unos dos puertos, así que los 30 puertos predeterminados admiten unas 15
sesiones simultáneas, más de las que recibe un nodo doméstico. Un rango de 20 a 30 puertos es
suficiente. Uno más amplio cuesta más y no soluciona nada. Con el proxy userland predeterminado
de Docker, cada puerto publicado cuesta unos 2,5 MB de memoria (Docker
inicia dos pequeños procesos de proxy por puerto; 101 puertos consumieron unos 250 MB);
con `"userland-proxy": false` no existen esos procesos. En cualquier caso,
el arranque y la eliminación del nodo tardan más con cada puerto: 101 puertos tardaron 3,7 s en
arrancar y 7,1 s en eliminarse, 300 tardaron 11,7 s y 19,2 s, y 1000 tardaron 51 s y
84 s. CashPilotClub acepta un rango de 300 puertos como máximo. Un nodo que ya se ejecuta
con un rango más amplio sigue funcionando, pero se rechaza su nuevo despliegue hasta que
se reduzca el rango. Si todas las sesiones de un nodo fallan, no es por falta de puertos; consulta
[Routers que reescriben los puertos de origen UDP](#routers-that-rewrite-udp-source-ports).
El valor predeterminado fue `56000:56100` hasta la
2.0.6 y `56000:56029` en las versiones 2.0.7 y 2.1.0, ambos dentro del rango efímero. Un nodo conserva
el rango que tiene registrado al volver a desplegarse, salvo que ese rango tenga más de
300 puertos. Para cambiarlo, configura `UDP_PORTS` con un
rango libre por debajo de 32768 distinto del predeterminado, como `23100:23129`, modifica
la redirección del router para que coincida y vuelve a desplegar. Un valor igual al predeterminado se interpreta
como un campo que se ha dejado intacto, así que se conservaría el rango registrado. Para adoptar
el propio valor predeterminado, elimina el servicio de esa máquina (su volumen de datos permanece)
y vuelve a desplegarlo.

Otra opción es conservar el rango registrado y reservarlo en el host para que el kernel deje
de asignar sus puertos a otros programas, y después volver a desplegar sin tocar el
router. Para
`56000:56100`, en la máquina que ejecuta el nodo, lee primero
`sysctl net.ipv4.ip_local_reserved_ports`: si ya enumera rangos, añade
`56000-56100` a ellos, separados por comas, y usa esa lista completa en los dos
comandos siguientes; si no, el primero eliminará las reservas que ya existen.

```bash
sudo sysctl -w net.ipv4.ip_local_reserved_ports=56000-56100
echo 'net.ipv4.ip_local_reserved_ports = 56000-56100' | sudo tee /etc/sysctl.d/90-mysterium-ports.conf
```

El archivo de `/etc/sysctl.d/` mantiene la reserva después de un reinicio. Una reserva solo
impide que el kernel asigne esos puertos por su cuenta: un programa de la máquina
que enlace uno de ellos por su número seguirá ocupándolo y el arranque del nodo fallará como
antes. El worker no puede leer el ajuste del host (se ejecuta en su propia red,
que tiene su propia copia), así que la advertencia de Fleet sobre el rango permanece después de
reservarlo; una vez reservado el rango, vuelve a desplegar de todos modos.

**Otro archivo sysctl puede anular la reserva durante el arranque.** Los archivos se leen
en orden y gana el último que establezca `net.ipv4.ip_local_reserved_ports`. Si un
archivo que se ordena después, como `99-something.conf`, también lo establece para otro
programa, tu reserva desaparecerá tras el siguiente reinicio sin que nada lo
indique. Busca todos los archivos que lo establecen:

```bash
# The file names are the "# /path" header lines; systemd-sysctl is usually not on PATH
# (older Debian without a merged /usr: /lib/systemd/systemd-sysctl)
/usr/lib/systemd/systemd-sysctl --cat-config | grep -E '^# /|reserved_ports'
# without systemd, as root so no file is skipped:
sudo grep -Rn reserved_ports /etc/sysctl.conf /etc/sysctl.d/ /run/sysctl.d/ \
  /usr/local/lib/sysctl.d/ /usr/lib/sysctl.d/ /lib/sysctl.d/ 2>/dev/null
```

En la primera salida, la línea `reserved_ports` pertenece al encabezado inmediatamente superior.

Pon la lista combinada completa en un archivo, comenta la línea en todos los demás
archivos que la establezcan y vuelve a leer `sysctl net.ipv4.ip_local_reserved_ports`
después del siguiente reinicio. Si el otro archivo pertenece a un paquete o a una herramienta que
lo reescribe, tu edición no durará: en su lugar, dale a tu archivo un nombre que se ordene después,
de modo que la lista combinada se lea la última. Con `systemd-sysctl` (el
primer comando anterior), gana el último archivo de su salida; solo lee
`/etc/sysctl.conf` mediante un enlace `99-sysctl.conf`, así que un archivo con un nombre
posterior a ese, como `zz-mysterium.conf`, sigue teniendo prioridad. Con
`sysctl --system` y sin systemd, `/etc/sysctl.conf` se lee después de todos los
directorios y ningún nombre de archivo se ordena después: si el otro ajuste está ahí, pon
la lista combinada en esa línea. Si una herramienta reescribe el propio `/etc/sysctl.conf`,
establece la lista combinada en los ajustes de esa herramienta, o su siguiente reescritura eliminará
tu reserva.

**Un firewall propio en `DOCKER-USER` puede descartar las sesiones.** Cuando el
nodo está en el bridge de CashPilotClub, los paquetes de los clientes dirigidos a su rango UDP se reenvían
a un contenedor, ya no se entregan al propio host. Pasan por la cadena
`DOCKER-USER` de Docker. Si la tuya termina con una regla que descarta lo que llega desde
internet, como `-i <wan interface> -j DROP`, todas las sesiones dirigidas al
rango redirigido se descartan ahí. Añade una regla justo encima de ese descarte,
con tu propia interfaz y rango, y debajo de las reglas de denegación que ya
tengas, para que sigan aplicándose. Devuelve el paquete a las reglas propias de Docker
en lugar de aceptarlo, así que el filtro de Docker para puertos no publicados sigue
aplicándose. Busca la posición del descarte con
`sudo iptables -L DOCKER-USER --line-numbers` e inserta en ese número. `cp-isolated` es el bridge que crea CashPilotClub; en una
red propia (`CASHPILOT_CONTAINER_NETWORK`), usa el bridge de esa red:

```bash
sudo iptables -I DOCKER-USER <drop's line number> -i <wan interface> -o cp-isolated -p udp --dport <start>:<end> \
  -m conntrack --ctstate DNAT --ctorigdstport <start>:<end> -j RETURN
```

Cuando un paquete llega a esta
cadena, Docker ya ha reescrito el destino, así que `--dport` por sí solo también coincidiría con otro contenedor que asigne
otro puerto del host a un puerto de este rango. La coincidencia `--ctorigdstport` comprueba
también el puerto al que se envió el paquete, y `--ctstate DNAT` comprueba que Docker lo
reescribió, algo que solo ocurre con un puerto publicado. El nodo publica su rango 1:1 y
ocupa esos puertos del host, así que solo coinciden sus propias sesiones.

Después, guarda la regla donde tu arranque cargue las reglas (por ejemplo,
`/etc/iptables/rules.v4` con `netfilter-persistent`), en el mismo orden, o
desaparecerá tras un reinicio. Compara el archivo guardado con la cadena activa
(`sudo iptables -S DOCKER-USER`), porque pueden divergir, y vuelve a comprobar la
cadena activa después del siguiente reinicio.

La propia comprobación del nodo lo confirma. Anota la hora justo después del cambio,
espera a una sesión nueva y lee solo el registro desde esa hora, para que un
acierto anterior no responda por ella:

```bash
T=$(date -u +%Y-%m-%dT%H:%M:%SZ)   # right after the change
# ...after a new session:
docker logs --since "$T" cashpilot-mysterium 2>&1 | grep -E 'are reachable|Failed to check manual ports'
```

Debería mostrar `All ports [...] are reachable`. Esa línea abarca los puertos entre
sus corchetes, así que compáralos con tu rango.

**Compruébalo.** Después de algunas sesiones, en la máquina que ejecuta el nodo:

```bash
docker logs cashpilot-mysterium 2>&1 | grep -o 'Method:[a-z]* Success:[a-z]*' | sort | uniq -c
```

`Method:manual Success:true` significa que los paquetes de los compradores llegan al nodo mediante la
redirección. No demuestra que las sesiones funcionen: para eso también hace falta que las
respuestas del nodo salgan desde los puertos que anunció, y un router que reescribe los puertos
de origen UDP lo impide mientras esta línea sigue siendo `true` (consulta
[Routers que reescriben los puertos de origen UDP](#routers-that-rewrite-udp-source-ports)).
Solo las líneas `Method:manual Success:false`, cada una seguida de
`Method:holepunching`, significan que la redirección no funciona. `/nat/type` del nodo sigue
mostrando `prcone` tanto si la redirección funciona como si no, así que no te guíes por él.

CashPilotClub también lo comprueba cada 30 minutos. Cuando un nodo ha tenido al menos cinco
conexiones directas fallidas y ninguna correcta en las últimas 6 horas, el
panel lo incluye en **Needs fixing** (Necesita corrección) con el rango y la dirección que hay que redirigir.
El elemento desaparece por sí solo cuando una sesión conecta directamente. Un nodo que aún no tiene
sesiones no se marca. El panel vuelve a cargar su lista cada hora o cuando
lo abres.

En esa misma ronda de 30 minutos, el worker también pregunta al propio nodo, en modo de solo lectura,
por el estado de monitorización de Mysterium y las cinco últimas sesiones completadas.
Incluye el nodo en **Needs fixing** cuando el estado de monitorización es `failed`
y cuando cada una de esas cinco sesiones terminó al cabo de aproximadamente un minuto sin haber transportado datos. Una vez descartados
la falta de `/dev/net/tun` o de `SETUID`/`SETGID`, ambos apuntan al
problema de la siguiente sección.

### Routers que reescriben los puertos de origen UDP { #routers-that-rewrite-udp-source-ports }

**Síntoma.** El nodo está en línea, su comprobación de puertos indica
`All ports [...] are reachable` y el registro muestra `Method:manual Success:true`, pero no genera
ganancias. Todas las sesiones terminan al cabo de unos 60 segundos con 0 bytes en ambos sentidos:

```bash
docker exec cashpilot-mysterium wget -qO- \
  'http://127.0.0.1:4050/sessions?direction=Provided&status=Completed&page_size=10' \
  | grep -o '"duration":[0-9]*,"bytes_received":[0-9]*,"bytes_sent":[0-9]*'
```

`/node/monitoring-status` responde `{"status":"failed"}`,
`/node/monitoring-agent-statuses` muestra `connect_fail` sin
`tun_device_problem`, la comprobación STUN del nodo registra `NATType:restricted` donde una
línea que funciona muestra `full`
(`docker logs cashpilot-mysterium 2>&1 | grep -o 'NATType:[a-z]*' | sort | uniq -c`),
y el discovery de Mysterium deja de ofrecer el nodo a la mayoría de los compradores. La falta de
`SETUID`/`SETGID` o de `/dev/net/tun` tiene un aspecto muy parecido; descártalas primero
con [la sección siguiente](#running-but-not-earning-monitoring-failed-quality-0).

**Causa.** El router delante de la máquina usa una asignación dependiente de la dirección
que se activa tras recibir tráfico entrante. Mientras no ha llegado nada a
un puerto externo P, los flujos salientes desde P conservan su número. En cuanto llega un paquete
desde fuera a P, todos los flujos salientes posteriores desde P hacia una dirección
diferente salen con un puerto de origen reescrito. Ocurre independientemente de que el
paquete llegue a algo: los puertos que descarta el firewall del host también se ven afectados.

Todas las sesiones de Mysterium hacen exactamente eso. Antes de una sesión, la comprobación de puertos
del nodo hace que un servidor de eco envíe un paquete entrante al puerto de la sesión, de modo que ese puerto
queda marcado. Después, el nodo responde al comprador desde ese puerto, el router
reescribe el puerto de origen de la respuesta y el cliente del comprador la descarta, porque
procede de un puerto que el nodo nunca ofreció. La sesión se establece, no transporta
ni un byte y caduca. El tráfico entrante funciona en todo momento, así que todas las comprobaciones que solo
prueban la entrada se superan. Un rango `UDP_PORTS` más amplio no ayuda: cada sesión
marca su propio puerto antes de usarlo.

Algunos de estos equipos (a menudo un equipo de fibra del ISP con router integrado) también
reservan los puertos UDP salientes por pares: cuando asignan el puerto P, retienen P XOR 1
(23000 y 23001, 23002 y 23003), y un flujo posterior desde el puerto asociado
sale con un puerto aleatorio. Esto es real, pero secundario. Por sí solo, reescribió
solo un pequeño porcentaje de puertos y casi ninguno en un rango amplio.

**Confírmalo.** La prueba decisiva consiste en enviar un paquete entrante a un puerto desde
otra red y después preguntar a un servidor STUN público qué puerto ve para un flujo
saliente desde ese mismo puerto. Necesita una segunda máquina fuera de tu red doméstica
(un punto de acceso de teléfono, un VPS, la conexión de un amigo) y unos minutos con el nodo
detenido, porque el nodo ocupa todos los puertos de `UDP_PORTS`. CashPilotClub incluye un
pequeño script para la parte de STUN, sin más dependencias que Python 3:
[`scripts/stun_port_pair.py`](https://github.com/GeiserX/CashPilot/blob/main/scripts/stun_port_pair.py).
Ejecútalo en un host Linux con Docker Engine: Docker Desktop (macOS, Windows) coloca
su propia NAT delante de cada contenedor, lo que reescribe todos los puertos independientemente de lo que haga
el router.

1. En la máquina del nodo, descarga primero el script y la imagen, para que nada
   tenga que descargarse mientras el estado del router está recién creado:

    ```bash
    curl -fsSLo /tmp/stun_port_pair.py \
      https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
    docker pull python:3.15.2-alpine
    ```

2. Elige dos puertos impares de `UDP_PORTS`, por ejemplo `23011` y `23021`, y detén el
   nodo con **Stop** (Detener) en el panel de CashPilotClub. Un simple `docker stop` no se
   registra como una detención intencionada, así que el worker puede volver a arrancar el nodo
   en mitad de la prueba. Puertos impares, porque el script prueba primero el puerto impar
   de cada par: su pareja par va después, y el efecto de emparejamiento
   siguiente puede reescribir ese sin ningún paquete desde fuera.
3. Desde la máquina externa, envía un paquete a `23021` en tu dirección pública
   (y nada a `23011`):
   `echo x | nc -u -w1 <your public IP> 23021`.
   `nc` no puede saber si el paquete llegó. Para asegurarte, obsérvalo en
   la máquina del nodo mientras lo envías:
   `sudo tcpdump -ni any -c 1 udp port 23021`. Si no aparece nada, el paquete
   se envió a la dirección equivocada o la redirección no cubre ese puerto, y
   dos puertos que devuelvan `kept` no demuestran nada.
4. En menos de un minuto, en la máquina del nodo, ejecuta el script en ambos pares en
   la red del host:

    ```bash
    docker run --rm --network host -v /tmp/stun_port_pair.py:/t.py:ro \
      python:3.15.2-alpine sh -c 'python /t.py --start 23010 --pairs 1; python /t.py --start 23020 --pairs 1'
    ```

5. Vuelve a arrancar el nodo con **Start** (Iniciar) en el panel.

Lee solo los dos puertos impares. En un router con esta asignación, `23021` devuelve
`REWRITTEN` y `23011` devuelve `kept`. En un router que funciona, ambos conservan su
número. Si `23011` también se reescribe, repite los pasos 2 a 5 con otros dos
puertos impares: pon el nuevo puerto en los comandos `nc` y `tcpdump` del paso 3 y
asigna a cada `--start` del paso 4 el número par inmediatamente inferior a uno de tus dos
puertos. Haz lo mismo cuando tu rango `UDP_PORTS` no contenga estos puertos. Si todos los puertos devuelven que se han reescrito,
algo reescribe todos los puertos; consulta más abajo.

Si se ejecuta sin el paquete entrante, el script solo detecta el efecto secundario de emparejamiento.
Sigue sirviendo para eso dentro del espacio de nombres de red del nodo con el
nodo en ejecución:

```bash
curl -fsSLo /tmp/stun_port_pair.py \
  https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
docker run --rm --network container:cashpilot-mysterium \
  -v /tmp/stun_port_pair.py:/t.py:ro python:3.15.2-alpine python /t.py
```

En un router que también empareja puertos, el puerto par de cada par aparece reescrito:

```
34101 -> 34101  kept
34100 -> 46948  REWRITTEN
34103 -> 34103  kept
34102 -> 46950  REWRITTEN
```

En una conexión que funciona, todos los puertos conservan su propio número. Cuando todos los puertos
aparecen reescritos, el script lo indica por separado: se trata de una NAT que
reescribe todos los puertos (una NAT simétrica, una NAT de operador, una VPN o la
propia NAT de Docker Desktop). La prueba solo mide puertos sin redirección, así que no
indica si tu redirección de `UDP_PORTS` llega al nodo: eso lo hace la comprobación de puertos
del propio nodo. Detrás de una NAT de operador no llega ninguna redirección; detrás de una VPN,
solo una cuyo proveedor te redirija puertos UDP.
El script termina con código
0 cuando se probaron todos los pares y todos los puertos conservaron su número, 1 cuando se reescribió
uno, 2 cuando no respondió ningún servidor STUN y 3 cuando no se reescribió nada,
pero algún par no pudo probarse por completo (un puerto que no pudo enlazarse o que no recibió
respuesta), así que el resultado no dice nada sobre el emparejamiento; ejecútalo de nuevo con
otro `--start`. Termina con código 4 cuando `--start` y `--pairs` no producen puertos
reales y 5 cuando la máquina no pudo abrir un socket. Primero prueba el servidor STUN de Google y, si
Google no responde, el de Cloudflare. Solo envía unos pocos paquetes a un servidor STUN público; no
toca el nodo. `--start` elige el primer puerto que se va a probar (por defecto, 34100);
mantenlo fuera de `UDP_PORTS`, cuyos puertos ocupa el nodo.

**Descarta la propia NAT del host.** Los paquetes del contenedor también pasan por la NAT de Docker
en el host antes de llegar al router. Esa NAT conserva el puerto de origen,
salvo que dos flujos coincidan en él, algo poco frecuente, pero entonces elige otro y
el script informa de `REWRITTEN` con un router que está bien. La reescritura del router
se repite, una coincidencia no, así que ejecuta el script dos veces. (La prueba decisiva
anterior se ejecuta en la red del host y no pasa en absoluto por la NAT de Docker).
Para verla directamente, mira la tabla de conexiones del host en el minuto posterior a una
ejecución (como root en el host, con la herramienta `conntrack` instalada):

```bash
conntrack -L -p udp --orig-port-src 34100
```

La segunda mitad de la línea es la respuesta tal como la espera el host. Cuando su
`dport=` sigue siendo `34100`, el host envió el paquete desde su propio puerto y
la reescritura ocurrió más allá de él, en el router. Cuando es diferente, la NAT del host
lo cambió y la prueba no dice nada sobre el router.

**Solución.** Un rango `UDP_PORTS` más amplio no ayuda con este tipo de router (consulta
*Causa*). Esto sí funciona:

1. **Modo bridge con tu propio router.** Pon el equipo del ISP en modo bridge (algunos
   ISP lo llaman modo ONT o «router off») y haz NAT en un router propio
   que conserve los puertos de origen y asigne independientemente del extremo (lo que
   suele llamarse endpoint-independent mapping o NAT «full cone»); la mayoría de
   los routers basados en Linux y OpenWrt lo hacen. Después, redirige `UDP_PORTS` en tu router.
   Si el propio equipo del ISP tiene un ajuste con uno de esos nombres, activarlo
   puede ser suficiente. Coste: toda la casa se queda sin conexión durante unos minutos
   y puede necesitar la ayuda del ISP.

Se probó sin éxito omitir la comprobación de puertos del nodo. Con
`traversal = "holepunching"` en el `config-mainnet.toml` del nodo, este
omite el método manual y su comprobación de puertos, y recurre a hole punching.
En un nodo afectado, funcionó durante 90 minutos: todos los intercambios de configuración registraron
`Method:holepunching Success:true`, pero ningún comprador llegó a confirmar y no se inició
ninguna sesión, y la monitorización siguió fallando. Los intentos se detenían después de
la respuesta de configuración del nodo mediante NATS, antes de cualquier paquete entre los pares, así que parte
de la causa podría estar del lado del comprador; todavía no se ha explicado por completo. No lo
recomendamos.

Vuelve a ejecutar la prueba decisiva después del cambio. Cuando un puerto que recibió un paquete
entrante conserva su número,
la monitorización de Mysterium vuelve a puntuar el nodo en unas horas, las siguientes sesiones
transportan datos y el elemento **Needs fixing** desaparece por sí solo.

### Dirección de la WebUI { #webui-address }

El nodo se ejecuta en su propio espacio de nombres de red, en el bridge con barrera de CashPilotClub. Su
WebUI escucha en todas las direcciones de ese espacio de nombres y el worker publica
el puerto 4449 en las direcciones del host indicadas en `UI_ADDRESS`. Por defecto, es
solo `127.0.0.1`: nada fuera de la máquina puede llegar a ella y CashPilotClub no
lo necesita. El worker lee el saldo y el total histórico del nodo desde la propia API Tequila del nodo, dentro del contenedor.

Para colocar delante un proxy inverso, añade la única dirección a la que se conecta el proxy y
mantén `127.0.0.1` en primer lugar, por ejemplo `127.0.0.1,172.18.0.1`:

- **Proxy en Docker en la misma máquina:** la puerta de enlace de la red de Docker
  del proxy (`docker network inspect <network> --format '{{(index .IPAM.Config 0).Gateway}}'`).
  Solo los contenedores de esa red pueden llegar a ella. Crea esa red antes de
  desplegar el nodo: Docker se niega a publicar en una dirección que el host no
  tiene y el despliegue falla.
- **Proxy en otra máquina:** la dirección de la LAN de esta máquina. Cualquier equipo de la LAN
  podrá entonces llegar a la WebUI. Un puerto publicado pasa por la redirección de Docker,
  así que una regla `INPUT` del host no lo restringe; limítalo con una regla en la
  cadena `DOCKER-USER` o mantén el proxy en la misma máquina.

Nunca uses `0.0.0.0`: eso publica la WebUI en todas las direcciones de la máquina.
La API Tequila (4050) nunca se publica; la WebUI llega a ella desde dentro
del nodo.

Una página de la WebUI que se carga indefinidamente desde otra máquina significa que algo en el
camino descarta la solicitud silenciosamente: NAT, un hipervisor sin redirección de puertos o
un firewall. El navegador espera hasta que caduca. Comprueba dos cosas. Primero, ¿está publicado
el puerto 4449 en la dirección que abriste (`docker ps` muestra los enlaces)? Si
no lo está, una LAN normal muestra «connection refused» de inmediato, pero una NAT o un
firewall intermedios lo convierten en una espera interminable. Segundo, si 4449 está
publicado ahí, un firewall del camino todavía lo descarta: permítelo en la
cadena `DOCKER-USER` o redirígelo en el hipervisor. El túnel SSH
(`ssh -L 4449:127.0.0.1:4449 <host>` y después visita `http://127.0.0.1:4449`)
evita ambos problemas.

El botón **Node settings** (Ajustes del nodo) de my.mystnodes.com enlaza a la IP local que informa
el nodo. Para un nodo en el bridge de CashPilotClub, normalmente es la dirección interna
del contenedor, así que el botón no puede abrir la WebUI. Usa el túnel SSH
en su lugar ([mysteriumnetwork/node#3535](https://github.com/mysteriumnetwork/node/issues/3535)).

Configúrala en el formulario de despliegue y vuelve a desplegar el nodo de esa máquina; cada worker conserva
su propio valor. Para volver solo a loopback, introduce `localhost`: el formulario interpreta
el `127.0.0.1` precumplimentado como intacto y conserva la dirección registrada para esa
máquina.

### Página Activity { #activity-page }

Como el nodo tiene su propio espacio de nombres de red, la página [Activity](../activity.md)
(Actividad) lo lee como a cualquier otra app de ingresos. El tráfico que el nodo reenvía para
clientes de VPN lo enruta el kernel dentro de ese espacio de nombres y no aparece
ahí.

## Solución de problemas { #troubleshooting }

### «En ejecución pero sin ganancias»: monitorización fallida, calidad 0 { #running-but-not-earning-monitoring-failed-quality-0 }

**Síntoma.** El contenedor está en marcha y sus registros parecen correctos. MystNodes te envía un correo con el mensaje
*«we're temporarily unable to track its status»*. El panel no muestra ninguna puntuación
de calidad y las ganancias no aumentan.

**Causa.** El nodo no puede activar su interfaz de VPN. Hay dos formas de que
ocurra y, desde fuera, parecen iguales: el nodo sigue arrancando, sigue
registrándose y anunciándose a la red, y no transporta tráfico.

1. **Falta `/dev/net/tun` en el contenedor.** Mysterium sirve `wireguard`
   y `dvpn` a través de él.
2. **Al contenedor le faltan las capabilities `SETUID` y `SETGID`.** El nodo se ejecuta
   como root y aun así configura su interfaz y su firewall mediante
   `sudo ip ...` y `sudo iptables ...`. sudo cambia el uid y el gid durante el proceso,
   y un contenedor iniciado con `--cap-drop ALL` no puede hacerlo a menos que esas dos
   capabilities se vuelvan a añadir. El dispositivo puede estar presente y ser correcto y aun así
   el nodo no puede usarlo.

**Confírmalo.** Pregunta al propio nodo. Su API Tequila (4050) no está publicada en
el host, así que pregunta desde dentro del contenedor:

```bash
docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-agent-statuses
```

Un dispositivo ausente (causa 1) tiene este aspecto:

```json
{"statuses":{"data_transfer":{"tun_device_problem":14},
             "scraping":{"tun_device_problem":14},
             "monitoring":{"connect_fail":5,"tun_device_problem":1}}}
```

Con el dispositivo presente y las capabilities ausentes (causa 2), el nodo informa
solo de `connect_fail`:

```json
{"statuses":{"data_transfer":{"connect_fail":2},
             "monitoring":{"connect_fail":2},
             "scraping":{"connect_fail":4}}}
```

En ambos casos, `docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-status` devuelve
`{"status":"failed"}`.

Después, comprueba cada causa. Ambos comandos se ejecutan dentro de los límites del propio contenedor, así que
fallan exactamente cuando lo hace el nodo:

```bash
docker exec cashpilot-mysterium ls -l /dev/net/tun
# "No such file or directory" means cause 1

docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
# "sudo: PERM_SUDOERS: setresuid(-1, 1, -1): Operation not permitted" means cause 2
```

La causa 2 también aparece en el registro del contenedor, durante el arranque y una vez por cada
sesión intentada:

```bash
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'   # anything above 0
```

**Solución.** Si CashPilotClub desplegó el contenedor, **vuelve a desplegar Mysterium desde el
panel** con CashPilotClub v1.36.6 o posterior y el worker en la misma versión.
El panel incluye el nodo en **Needs fixing** con un botón **Redeploy** (Volver a desplegar).
El catálogo declara el dispositivo y las capabilities, el nuevo despliegue aplica ambos
y se reutiliza el volumen `mysterium-data`, así que el nodo conserva su identidad.

Comprueba primero el montaje:
`docker inspect cashpilot-mysterium --format '{{range .Mounts}}{{.Type}} {{.Name}}{{.Source}}{{println}}{{end}}'`.
Si indica `bind`, el contenedor se creó o modificó fuera de CashPilotClub y un
nuevo despliegue lo trasladaría al volumen `mysterium-data`, que contiene una identidad
diferente. Usa los pasos manuales siguientes para ese contenedor.

Para un contenedor creado fuera de CashPilotClub, vuelve a crearlo con el dispositivo y las
tres capabilities. Monta el **mismo** directorio o volumen de datos que usa ahora
el contenedor (`docker inspect cashpilot-mysterium --format '{{json .Mounts}}'`); uno
diferente inicia una nueva identidad de nodo.

```bash
docker create --name cashpilot-mysterium \
  --network cashpilot-isolated --restart no --runtime runc \
  -p 127.0.0.1:4449:4449 -p 23000-23029:23000-23029/udp \
  --cap-drop ALL --cap-add NET_ADMIN --cap-add SETUID --cap-add SETGID \
  --device /dev/net/tun \
  --security-opt no-new-privileges:true \
  -v /path/to/your/myst/data:/var/lib/mysterium-node \
  mysteriumnetwork/myst:1.39.9-alpine \
  --ui.address=0.0.0.0 --tequilapi.address=127.0.0.1 \
  --firewall.protected.networks=10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,127.0.0.0/8,100.64.0.0/10,169.254.0.0/16 \
  --udp.ports=23000:23029 \
  service --agreed-terms-and-conditions
```

Si un proxy inverso llega a la WebUI de este nodo, añade un `-p <address>:4449:4449` por
cada dirección a la que se conecte. La protección del worker solo cubre los nodos que desplegó
CashPilotClub, así que este contenedor creado a mano se crea, pero no se inicia, y no tiene
política de reinicio: Docker no debe iniciarlo antes de que el worker haya colocado la barrera.
Inícialo, ahora y después de cada reinicio, solo cuando la regla del host de la barrera
esté presente (backend de nftables; con `iptables-legacy`, prueba
`sudo iptables-legacy -t mangle -S CP-IN | grep -q host` en su lugar):

```bash
sudo nft list table ip cashpilot 2>/dev/null | grep -q 'comment "host"' \
  && docker start cashpilot-mysterium || echo "fence not in place: node left stopped"
```

Esto comprueba que la tabla existe, no todas sus reglas, como hace el worker.
Un nuevo despliegue desde el panel no toma el control de este contenedor: detrás
del proxy del socket de Docker, el worker no puede detener ni eliminar un contenedor que no
inició, así que el nuevo despliegue falla hasta que elimines este tú mismo. Un nodo
que despliega el worker conserva su identidad en el volumen `mysterium-data`, así que será
un nodo nuevo a menos que ese volumen ya contenga los datos de este nodo.

Comprueba que funcionó:

```bash
docker exec cashpilot-mysterium sh -c 'ip tuntap add dev probe mode tun && echo TUN_OK && ip link del probe'
docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'        # expect 0
docker logs cashpilot-mysterium 2>&1 | grep -i wireguard | tail -3   # expect "Wireguard: started"
```

**Tu identidad está a salvo.** Reside en el directorio de datos montado
(`/var/lib/mysterium-node/keystore/`), no en el contenedor, así que volver a crear el
contenedor conserva la misma identidad del nodo y su reputación acumulada. Confírmalo
con `docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/identities`
(la API Tequila solo escucha dentro del nodo); la dirección no debe haber cambiado.

**En el host**, `/dev/net/tun` debe existir (`ls -l /dev/net/tun`). Si no
existe, carga el módulo con `modprobe tun`.

La monitorización propia de MystNodes tarda un tiempo en volver a puntuar un nodo después de la corrección. Espera
varias horas antes de juzgarlo por el panel en lugar de por el propio
`monitoring-agent-statuses` del nodo.

> **Corregido en el catálogo.** Declara `/dev/net/tun` desde la v1.5.1 y las
> capabilities `SETUID` y `SETGID` desde la v1.36.6, así que un contenedor que despliegue
> CashPilotClub recibe todo ello. Un contenedor desplegado antes conserva su configuración antigua
> hasta que lo vuelvas a desplegar desde la UI.
