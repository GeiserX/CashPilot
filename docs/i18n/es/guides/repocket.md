---
source_hash: 6ecd980dc2a9
---
# Repocket { #repocket }

> **Categoría:** Compartir ancho de banda | **Estado:** Activo
>
> **Sitio web:** [repocket.com](https://link.repocket.com/b1zM)
>
> <small>Enlace de referido: el mantenedor de CashPilotClub puede ganar una comisión con él.</small>

## Descripción { #description }

Repocket te permite obtener ingresos pasivos compartiendo el ancho de banda de internet que no utilizas. Las IP residenciales son las que más ganancias generan; se aceptan IP de VPS y centros de datos con tarifas más bajas. El contenedor de Docker se autentica con el correo electrónico de tu cuenta y una clave de API del panel de Repocket (no con tu contraseña).

## Estimaciones de ganancias { #earning-estimates }

| Métrica | Valor |
|--------|-------|
| Rango mensual | $0 - $4 (estimación) |
| Por | dispositivo |
| Pago mínimo | $4 ($2 después del primer pago) |
| Frecuencia de pago | A solicitud |
| Métodos de pago | Tarjeta regalo (Tremendous), cripto (USDT en Polygon) |

> Las IP residenciales generan más ganancias. Se aceptan IP de VPS y centros de datos, pero con tarifas más bajas.

## Retirar fondos { #cashing-out }

Repocket establece el mínimo para cada cuenta: $4 antes del primer pago y $2 después, en octubre de 2026, muy por debajo de los $20 que solía anunciar. Métodos: Tremendous (a tu correo electrónico) o USDT en Polygon. Cada solicitud se confirma desde un enlace enviado por correo electrónico en un plazo de 2 horas y solo puede haber una solicitud pendiente a la vez. En octubre de 2026, Repocket rechazó una solicitud de Tremendous con «Please, message support», mientras que USDT en Polygon sí se procesó.

## Requisitos { #requirements }

| Requisito | Valor |
|-------------|-------|
| IP residencial | Sí |
| Dispositivos por cuenta | Repocket puede imponer límites. Sus condiciones no establecen un tope fijo. |
| Ancho de banda mínimo | Ninguno |
| GPU necesaria | No |
| Almacenamiento mínimo | Ninguno |
| Plataformas compatibles | Docker, Windows, Macos, Linux, Android |

## Instrucciones de configuración { #setup-instructions }

### 1. Crea una cuenta { #1-create-an-account }

Regístrate en [Repocket](https://link.repocket.com/b1zM).

<small>Enlace de referido: el mantenedor de CashPilotClub puede ganar una comisión con él.</small>

### 2. Obtén tu clave de API { #2-get-your-api-key }

Inicia sesión y abre [Bandwidth sharing](https://app.repocket.com/dashboard/share-internet) (Compartir ancho de banda). Copia la **API key** (clave de API) que aparece bajo **Use this API key with Docker** (Usar esta clave de API con Docker). Esta clave de API, y no la contraseña de tu cuenta, es la que usa el contenedor de Docker para autenticarse.

### 3. Despliega con CashPilotClub { #3-deploy-with-cashpilot }

En la interfaz web de CashPilotClub, abre **Catalog** (Catálogo) y haz clic en **Add** (Añadir) en la fila de **Repocket**, o haz clic en **+ Add service** (Añadir servicio) en la barra superior y selecciónalo ahí. Introduce el correo electrónico de tu cuenta y la clave de API y haz clic en **Deploy Repocket** (Desplegar Repocket). La clave es un UUID de versión 4: ocho caracteres hexadecimales, después tres grupos de cuatro y luego doce, separados por guiones. CashPilotClub rechaza cualquier otro valor antes de contactar con el worker, de modo que una contraseña pegada por error nunca llega al contenedor. El recolector de ganancias de **Settings → Earnings collection** (Ajustes → Recolección de ganancias) es un inicio de sesión independiente con el correo electrónico y la contraseña de tu cuenta; no configura el contenedor.

### Recuperar un contenedor que se reinicia constantemente { #recover-a-container-that-keeps-restarting }

Un contenedor de Repocket iniciado con una contraseña, o cualquier otro valor incorrecto, en `RP_API_KEY` registra un error 403 `Access denined.` (esa grafía es de Repocket), termina y Docker lo reinicia. Cambiar la imagen de CashPilotClub o reiniciar el contenedor no modifica su entorno, así que la única solución es un contenedor nuevo:

1. Abre Repocket en el panel y haz clic en **Remove** (Eliminar). No se pierde nada: Repocket conserva tu saldo y tus dispositivos en su lado.
2. Vuelve a desplegar Repocket e introduce la clave de API de la [página Bandwidth sharing](https://app.repocket.com/dashboard/share-internet). CashPilotClub ahora rechaza el antiguo valor registrado, así que un nuevo despliegue no puede recuperarlo.
3. Comprueba los registros del contenedor y su número de reinicios después de un minuto para confirmar que se conecta.

## Configuración de Docker { #docker-configuration }

- **Imagen:** `repocket/repocket`
- **Plataformas:** linux/amd64, linux/arm64

### Variables de entorno { #environment-variables }

| Variable | Etiqueta | Obligatoria | Secreto | Descripción |
|----------|-------|:--------:|:------:|-------------|
| `RP_EMAIL` | Email | Sí | No | El correo electrónico de tu cuenta de Repocket |
| `RP_API_KEY` | API Key (UUIDv4, no es tu contraseña) | Sí | Sí | Tu clave de API de Repocket de la página Bandwidth sharing del panel (no la contraseña de tu cuenta) |
