---
source_hash: f89d5b1e3199
---
# Traffmonetizer { #traffmonetizer }

> **Categoría:** Compartir ancho de banda | **Estado:** Activo
>
> **Sitio web:** [Traffmonetizer](https://traffmonetizer.io/?aff=2111758)
>
> <small>Enlace de referido: el mantenedor de CashPilotClub puede ganar una comisión con él.</small>

## Descripción { #description }

Traffmonetizer te permite monetizar tu tráfico de internet compartiendo ancho de banda con empresas verificadas. Sus [condiciones](https://traffmonetizer.io/terms-of-service) solo permiten una IP residencial y prohíben servidores, VPN y proxies, así que no debe ejecutarse en un VPS. Usa una autenticación sencilla basada en un token que se pasa mediante argumentos de la línea de comandos. Es compatible con arquitecturas ARM para Raspberry Pi y dispositivos similares.

## Estimaciones de ganancias { #earning-estimates }

| Métrica | Valor |
|--------|-------|
| Pago mínimo | $10 |
| Frecuencia de pago | A solicitud |
| Métodos de pago | Cripto, banco |

> Las ubicaciones de EE. UU. y la UE generan más ganancias. Cada conexión doméstica en la que lo ejecutes aporta su propia IP residencial. Las condiciones prohíben las VPN y los proxies, así que un proxy no sirve para añadir IP.

> **Una IP pública comparte el tráfico.** Cuando varios dispositivos usan la misma IP residencial, Traffmonetizer reparte el tráfico entre ellos. Añadir dispositivos a esa conexión no aumenta las ganancias totales.

## Retirar fondos { #cashing-out }

Mínimo de $10. PayPal ya no se ofrece. Guarda primero un método de pago en el perfil: USDT en Solana o TON (las comisiones más bajas), Arbitrum (comisiones bajas) o Tron TRC20 (comisiones de red altas), o bien una transferencia bancaria a partir de $1.000. La primera dirección que guardes se aplica de inmediato; para cambiarla más adelante necesitas confirmarla por correo electrónico. El panel puede pedirte un contacto de mensajería (WhatsApp, Telegram o Skype) antes del primer retiro. Una solicitud paga dólares enteros y los céntimos permanecen en el saldo.

## Cambio de dominio (noviembre de 2026) { #domain-move-to-traffmonetizerio-november-2026 }

El 2 de noviembre de 2026, el dominio antiguo dejó de resolverse: el registrador suspendió el dominio. Traffmonetizer trasladó el sitio web, el panel y la API a un dominio nuevo, lo anunció por correo electrónico el 3 de noviembre y publicó ese mismo día una nueva imagen `traffmonetizer/cli_v2`. Los contenedores con la imagen anterior siguen registrando `Status: [any ip] - disconnected` y no generan ninguna ganancia.

Si ejecutabas Traffmonetizer antes del cambio:

1. **Elimina el contenedor de los VPS y servidores.** No ejecutes Traffmonetizer en un VPS ni en un servidor. Si ya se ejecuta ahí, elimina el contenedor en CashPilotClub.
2. **Vuelve a desplegarlo solo en workers residenciales.** En cada worker con una IP residencial, abre la fila de Traffmonetizer en CashPilotClub y vuelve a desplegarlo sin cambiar nada. El despliegue descarga la nueva imagen y conserva tu token y el nombre del dispositivo. Después, `docker logs cashpilot-traffmonetizer` debería mostrar `connected`. Tu token actual sigue funcionando para el contenedor.
3. **Sustituye el token del recolector de ganancias si se rechaza.** El token que habíamos copiado del panel antiguo recibió `401 Unauthorized` de la nueva API, y uno nuevo del nuevo panel funcionó de inmediato. Si CashPilotClub indica que tu token de Traffmonetizer se ha rechazado, inicia sesión en tu panel de Traffmonetizer, copia `authToken` como en el paso 2 de la configuración y pégalo en **Settings → Earnings collection** (Ajustes → Recolección de ganancias).

La cuenta, el saldo y los dispositivos se trasladaron sin cambios. Los enlaces de referido del dominio antiguo dejaron de funcionar. Si compartes tu propio enlace de referido de Traffmonetizer, conserva tu parte `?aff=<your code>` y cambia solo el dominio por el actual, el mismo dominio que el del enlace de registro de abajo.

## Requisitos { #requirements }

| Requisito | Valor |
|-------------|-------|
| IP residencial | Sí (las condiciones prohíben servidores, VPN y proxies) |
| Dispositivos por IP | Ilimitados |
| Ancho de banda mínimo | Ninguno |
| GPU necesaria | No |
| Almacenamiento mínimo | Ninguno |
| Plataformas compatibles | Docker, Windows, Macos, Android |

## Instrucciones de configuración { #setup-instructions }

### 1. Crea una cuenta { #1-create-an-account }

Regístrate en [Traffmonetizer](https://traffmonetizer.io/?aff=2111758).

<small>Enlace de referido: el mantenedor de CashPilotClub puede ganar una comisión con él.</small>

### 2. Obtén tus credenciales { #2-get-your-credentials }

Inicia sesión en tu panel de Traffmonetizer, pulsa F12, abre **Application → Local Storage → la entrada del panel de Traffmonetizer** y copia el valor de `authToken`. El recolector de ganancias de CashPilotClub usa el mismo token, en **Settings → Earnings collection** (Ajustes → Recolección de ganancias).

### 3. Despliega con CashPilotClub { #3-deploy-with-cashpilotclub }

Elige un worker con una IP residencial. En la interfaz web de CashPilotClub, abre **Catalog** (Catálogo) y haz clic en **Add** (Añadir) en la fila de **Traffmonetizer**, o haz clic en **+ Add service** (Añadir servicio) en la barra superior y selecciónalo ahí. Pega tu token y haz clic en **Deploy Traffmonetizer** (Desplegar Traffmonetizer).

## Configuración de Docker { #docker-configuration }

- **Imagen:** `traffmonetizer/cli_v2`
- **Plataformas:** linux/amd64, linux/arm64, linux/arm/v7. Docker Hub etiqueta todas las tags de esta imagen como `linux/amd64`, incluidas las compilaciones ARM reales, así que Docker no puede elegirlas por sí mismo. CashPilotClub despliega `arm64v8` en un worker ARM de 64 bits y `arm32v7` en uno de 32 bits, según la arquitectura que informa el worker. Si lo ejecutas manualmente en una Raspberry Pi, usa explícitamente la tag `arm64v8` (o `arm32v7`).

### Variables de entorno { #environment-variables }

| Variable | Etiqueta | Obligatoria | Secreto | Descripción |
|----------|-------|:--------:|:------:|-------------|
| `TRAFFMONETIZER_TOKEN` | Token | Sí | Sí | El valor de `authToken` en Local Storage de tu navegador en el panel actual |
| `TRAFFMONETIZER_DEVICE_NAME` | Device name | No | No | Nombre que se muestra en el panel para gestionar el dispositivo (por defecto: `cashpilot-{hostname}`) |
| `HOME` | Data folder | No | No | Dónde guarda el agente su ID de dispositivo, dentro del volumen de datos. Déjalo como está (por defecto: `/var/lib/tm`) |

### ID de dispositivo { #device-id }

El agente guarda su ID de dispositivo en `$HOME/.config/traffmonetizer/cli_device_ids.json`. CashPilotClub establece `HOME=/var/lib/tm` y monta ahí el volumen `traffmonetizer-data`, como hace la propia [página de Docker Hub](https://hub.docker.com/r/traffmonetizer/cli_v2) de Traffmonetizer, así que el dispositivo conserva su ID tras las actualizaciones de imagen y los nuevos despliegues. Cada copia adicional en un worker recibe su propio volumen (`traffmonetizer-data-2`, `-3`, ...) y su propio ID de dispositivo. Al eliminar una copia se elimina su volumen.

Las copias desplegadas antes de que existiera el volumen guardaban el ID en el propio contenedor, así que cada actualización registraba un dispositivo nuevo. El primer despliegue tras la actualización crea los volúmenes, y cada copia se registra una vez como dispositivo nuevo. Después conserva su ID. Elimina los dispositivos antiguos sin conexión en el panel de Traffmonetizer si quieres una lista ordenada.
