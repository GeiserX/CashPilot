---
source_hash: f6f89c71889f
---
# Honeygain { #honeygain }

> **Categoría:** Compartir ancho de banda | **Estado:** Activo
>
> **Sitio web:** [honeygain.com](https://dashboard.honeygain.com/ref/SERGIB4014)
>
> <small>Enlace de referido: el mantenedor de CashPilotClub puede ganar una comisión con él.</small>

## Descripción { #description }

Comparte tu ancho de banda de internet sin usar y obtén ingresos pasivos. Honeygain dirige por tu conexión tráfico de inteligencia web, distribución de contenidos y estudios de mercado. Es una de las plataformas para compartir ancho de banda más consolidadas, con más de 12 millones de usuarios y más de 1 millón de pagos completados.

## Estimaciones de ganancias { #earning-estimates }

| Métrica | Valor |
|--------|-------|
| Rango mensual | $0 - $5 (estimación) |
| Por | dispositivo |
| Pago mínimo | $20 |
| Frecuencia de pago | A solicitud |
| Métodos de pago | PayPal, cripto |

> Varía según la ubicación. Las IP de EE. UU. y la UE generan más ganancias. Máximo de 10 dispositivos por cuenta.

## Retirar fondos { #cashing-out }

Mínimo de $20 (20 000 créditos). Hay dos opciones: PayPal a través de Tipalti, con una comisión de aproximadamente el 15 %, o créditos de JumpTask sin comisión, pagados en una cartera de JumpTask. Una solicitud necesita un código de 6 dígitos enviado por correo electrónico. El primer pago por PayPal permanece «waiting for details» hasta que te registras en Tipalti desde el enlace que te envían por correo. Ese enlace solo funciona una vez, así que ábrelo cuando puedas terminar el proceso de una sola vez y tengas el teléfono a mano: después de configurar una contraseña, Tipalti te hace confirmar un número de móvil por SMS (los códigos caducan en pocos minutos), luego te pide tu nombre, dirección, país y fecha de nacimiento, y tu dirección de PayPal. Tipalti cobra $2.02 por pago; elige USD para evitar su comisión de conversión de divisa del 1.9-3 %. El pago llega en un plazo de 2 días laborables. El saldo sale de tu cuenta en cuanto lo solicitas, incluso mientras el pago espera a Tipalti. Cada inicio de sesión posterior en Tipalti envía un nuevo código por SMS, salvo que marques la opción de recordar el dispositivo durante 30 días. En octubre de 2026, Tipalti no pidió ningún formulario fiscal a un beneficiario en España.

## Requisitos { #requirements }

| Requisito | Valor |
|-------------|-------|
| IP residencial | Sí |
| Dispositivos por IP | 1 |
| Dispositivos por cuenta | 10 |
| Ancho de banda mínimo | Ninguno |
| GPU necesaria | No |
| Almacenamiento mínimo | Ninguno |
| Plataformas compatibles | Docker, Windows, Macos, Linux, Android |

## Instrucciones de configuración { #setup-instructions }

### 1. Crea una cuenta { #1-create-an-account }

Regístrate en [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014).

<small>Enlace de referido: el mantenedor de CashPilotClub puede ganar una comisión con él.</small>

### 2. Obtén tus credenciales { #2-get-your-credentials }

El contenedor inicia sesión con el correo electrónico y la contraseña que usas en dashboard.honeygain.com. El recolector de ganancias de CashPilotClub usa esos mismos dos datos, en **Settings → Earnings collection** (Ajustes → Recolección de ganancias).

### 3. Despliega con CashPilotClub { #3-deploy-with-cashpilot }

En la interfaz web de CashPilotClub, abre **Catalog** (Catálogo) y haz clic en **Add** (Añadir) en la fila de **Honeygain**, o haz clic en **+ Add service** (Añadir servicio) en la barra superior y selecciónalo ahí. Introduce tu correo electrónico y contraseña y haz clic en **Deploy Honeygain** (Desplegar Honeygain).

## Cuando una copia deja de recibir trabajo { #when-one-copy-stops-getting-work }

Una copia de Honeygain puede seguir conectada y recibir casi ningún tráfico durante días mientras tus otras copias continúan funcionando. Su contenedor se ejecuta, su registro parece normal y tu saldo sigue creciendo gracias a las otras copias, así que nada más lo indica.

Si ejecutas dos o más copias, CashPilotClub compara el tráfico que envía cada una. Cuando una copia envía menos del 5 % de la mediana de las otras copias durante 12 horas seguidas, CashPilotClub te avisa en la campana y en tus notificaciones. La mediana también debe ser de al menos 10 MB por hora en cada una de esas horas, de modo que un período de poca actividad en todas las copias no genera ninguna alerta. La alerta desaparece cuando la copia vuelve a transportar tráfico. CashPilotClub no reinicia la copia por sí mismo. Revisa sus registros y reiníciala desde el panel si la interrupción continúa.

## Configuración de Docker { #docker-configuration }

- **Imagen:** `honeygain/honeygain`
- **Plataformas:** linux/amd64, linux/arm64, linux/arm/v7

### Variables de entorno { #environment-variables }

| Variable | Etiqueta | Obligatoria | Secreto | Descripción |
|----------|-------|:--------:|:------:|-------------|
| `HONEYGAIN_EMAIL` | Email | Sí | No | El correo electrónico de tu cuenta de Honeygain |
| `HONEYGAIN_PASSWORD` | Password | Sí | Sí | La contraseña de tu cuenta de Honeygain |
| `HONEYGAIN_DEVICE_NAME` | Device name | No | No | Nombre que se muestra en tu panel de Honeygain (por defecto: `cashpilot-{hostname}`) |
