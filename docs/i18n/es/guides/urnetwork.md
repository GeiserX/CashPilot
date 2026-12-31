---
source_hash: 42c60b5d878d
---
# URnetwork { #urnetwork }

> **Categoría:** Compartir ancho de banda | **Estado:** Activo
>
> **Sitio web:** [URnetwork](https://ur.io/c?bonus=1Q3G19)
>
> <small>Enlace de referido: el mantenedor de CashPilotClub puede ganar una comisión con él.</small>

## Descripción { #description }

URnetwork es una red descentralizada de VPN y de compartir ancho de banda. Ganas proporcionando ancho de banda como proveedor comunitario. El contenedor del proveedor se autentica con el correo electrónico y la contraseña de tu cuenta (el subcomando `auth-provide` del binario), guarda el JWT de la sesión en el volumen `urnetwork-data` y empieza a proporcionar servicio, sin que tengas que extraer ningún token manualmente.

## Estimaciones de ganancias { #earning-estimates }

| Métrica | Valor |
|--------|-------|
| Pago mínimo | No especificado |
| Frecuencia de pago | Por época (semanal), con reclamación |
| Métodos de pago | Cripto (SN25α en Bittensor) |

> Funciona en VPS y conexiones residenciales. Se paga en SN25α (subred 25 de Bittensor) por época semanal desde el 2026-10-06. Es compatible con el modo proxy para configuraciones con varias IP.

## Requisitos { #requirements }

| Requisito | Valor |
|-------------|-------|
| IP residencial | No |
| Ancho de banda mínimo | Ninguno |
| GPU necesaria | No |
| Almacenamiento mínimo | Ninguno |
| Plataformas compatibles | Docker, Windows, Macos, Linux, Android |

## Instrucciones de configuración { #setup-instructions }

### 1. Crea una cuenta { #1-create-an-account }

Regístrate en [URnetwork](https://ur.io/c?bonus=1Q3G19).

<small>Enlace de referido: el mantenedor de CashPilotClub puede ganar una comisión con él.</small>

### 2. Obtén tus credenciales { #2-get-your-credentials }

El proveedor inicia sesión con el correo electrónico y la contraseña de tu cuenta de URnetwork. ¿Necesitas una cuenta? Regístrate con [URnetwork](https://ur.io/c?bonus=1Q3G19). Si creaste la cuenta mediante el inicio de sesión de Google o Apple, configúrale primero una contraseña: el proveedor sin interfaz gráfica no tiene un navegador en el que completar un flujo de SSO.

### 3. Despliega con CashPilotClub { #3-deploy-with-cashpilotclub }

En la interfaz web de CashPilotClub, abre **Catalog** (Catálogo) y haz clic en **Add** (Añadir) en la fila de **URnetwork**, o haz clic en **+ Add service** (Añadir servicio) en la barra superior y selecciónalo ahí. Introduce tu correo electrónico y contraseña y haz clic en **Deploy URnetwork** (Desplegar URnetwork). El proveedor se autentica en el primer arranque (`Jwt written to /root/.urnetwork/jwt` en su registro), conserva la sesión en el volumen `urnetwork-data` y empieza a proporcionar servicio.

### 4. Recibe los pagos { #4-get-paid }

URnetwork paga a los proveedores en SN25α, el token de la subred 25 de Bittensor. Los créditos de Settlement v2 se acumulan sin caducidad.

1. Inicia sesión en tu cuenta de URnetwork y abre **Earnings** (Ganancias). El portal de suscripciones gestiona los pagos de las suscripciones.
2. Vincula tu coldkey de Bittensor y da tu consentimiento para los pagos.
3. Espera a un pago automático o usa **Claim now** (Reclamar ahora) cuando la página indique que cumples los requisitos. URnetwork cubre la comisión de red en ambas opciones.

Para reclamar directamente, usa una clave de gas EVM con saldo de TAO. SN25α se envía a tu coldkey. [API de liquidación de URnetwork](https://ur.io/docs/api/other)

> **¿Desplegaste URnetwork antes y nunca generó ganancias?** Las versiones de CashPilotClub anteriores a esta corrección pedían una variable `UR_AUTH_TOKEN` que el binario del proveedor nunca ha leído, así que el contenedor simplemente se ejecutaba sin autenticarse (problema #344). Actualiza CashPilotClub y vuelve a desplegar URnetwork desde el catálogo con tu correo electrónico y contraseña.

## Aplicación para Android { #android-app }

La aplicación de URnetwork para Android arranca como cliente VPN con **Provide mode** (Modo de proporcionar) en **Never** (Nunca). Instalarla e iniciar sesión no comparte nada ni genera ganancias hasta que actives la opción de proporcionar:

1. Abre **Account > Settings > Provide mode** (Cuenta > Ajustes > Modo de proporcionar) y elige **Always** (Siempre). (**Auto** (Automático) comparte públicamente solo mientras tu propia VPN está conectada; **Network** (Red) comparte solo con tus propios dispositivos). Justo debajo, deja desactivada la opción **Allow providing on cellular network** (Permitir proporcionar en la red móvil), a menos que quieras gastar datos móviles.
2. En **Settings > General** (Ajustes > General), activa **Ignore battery optimizations** (Ignorar optimizaciones de batería) para que Android no detenga el uso compartido en segundo plano.
3. Abre **Earnings** (Ganancias) y vincula una billetera de Bittensor para que se puedan enviar los pagos.

Al activar Provide mode, el tráfico de otras personas pasa por tu conexión.

## Configuración de Docker { #docker-configuration }

- **Imagen:** `bringyour/community-provider:g4-latest` (el canal de versiones que la [documentación del proveedor](https://docs.ur.io/provider) indica como el más estable)
- **Plataformas:** linux/amd64, linux/arm64

### Variables de entorno { #environment-variables }

| Variable | Etiqueta | Obligatoria | Secreto | Descripción |
|----------|-------|:--------:|:------:|-------------|
| `UR_USER_AUTH` | Email | Sí | No | El correo electrónico de tu cuenta de URnetwork |
| `UR_PASSWORD` | Password | Sí | Sí | La contraseña de tu cuenta de URnetwork (sin espacios); la usa `auth-provide` y la sesión persiste en el volumen |
