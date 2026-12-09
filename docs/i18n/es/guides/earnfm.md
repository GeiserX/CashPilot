---
source_hash: 2f856c71e097
---
# Earn.fm { #earnfm }

> **Categoría:** Compartir ancho de banda | **Estado:** Activo
>
> **Sitio web:** [earn.fm](https://earn.fm/ref/GEISYB91)
>
> <small>Enlace de referido: el mantenedor de CashPilotClub puede ganar una comisión con él.</small>

## Descripción { #description }

Earn.fm te paga por compartir tu ancho de banda de internet. Se autentica mediante una clave de API UUID del panel. Es una imagen de Docker ligera con un despliegue sencillo.

## Estimaciones de ganancias { #earning-estimates }

| Métrica | Valor |
|--------|-------|
| Rango mensual | $0 - $3 (estimación) |
| Por | dispositivo |
| Pago mínimo | $15 |
| Frecuencia de pago | A solicitud |
| Métodos de pago | Cripto, PayPal, tarjeta regalo, banco |

> Plataforma relativamente nueva. Las ganancias varían según la ubicación y la disponibilidad de ancho de banda.

## Retirar fondos { #cashing-out }

Mínimo de $15. Métodos: USDT en BEP20 o Polygon (comisión de $1) o TRC20 (comisión de $3), PayPal, tarjetas regalo de Amazon o Starbucks desde $15, o una transferencia bancaria desde $1.000 con las comisiones de transferencia deducidas. Antes del primer pago debes completar un perfil de facturación (nombre legal y dirección), que se usa para los recibos de pago.

## Requisitos { #requirements }

| Requisito | Valor |
|-------------|-------|
| IP residencial | Preferida; se permiten VPS y centros de datos |
| Dispositivos por IP | 1 |
| Ancho de banda mínimo | Ninguno |
| GPU necesaria | No |
| Almacenamiento mínimo | Ninguno |
| Plataformas compatibles | Docker, Linux |

## Instrucciones de configuración { #setup-instructions }

### 1. Crea una cuenta { #1-create-an-account }

Regístrate en [Earn.fm](https://earn.fm/ref/GEISYB91).

<small>Enlace de referido: el mantenedor de CashPilotClub puede ganar una comisión con él.</small>

### 2. Obtén tu clave de API { #2-get-your-api-key }

Después de registrarte, ve a [app.earn.fm](https://app.earn.fm) > Account Settings (Ajustes de la cuenta) y copia tu clave de API UUID.

### 3. Despliega con CashPilotClub { #3-deploy-with-cashpilot }

En la interfaz web de CashPilotClub, abre **Catalog** (Catálogo) y haz clic en **Add** (Añadir) en la fila de **Earn.fm**, o haz clic en **+ Add service** (Añadir servicio) en la barra superior y selecciónalo ahí. Pega tu clave de API y haz clic en **Deploy Earn.fm** (Desplegar Earn.fm).

La clave de API solo ejecuta el cliente. Para ver tu saldo en el panel de CashPilotClub, añade tu correo electrónico y contraseña de Earn.fm en **Settings → Earnings collection** (Ajustes → Recolección de ganancias).

## Operadores de flotas (Fleetshare) { #fleet-operators-fleetshare }

Earn.fm también ofrece un nivel para proveedores llamado **Fleetshare**, destinado a flotas más grandes. Fleetshare no aparece como servicio del catálogo de CashPilotClub: requiere la aprobación manual del equipo, un KYC en línea y un acuerdo de proveedor firmado, y su imagen de contenedor usa la red del host y descarga Watchtower, lo que entra en conflicto con los valores predeterminados de aislamiento de red e imágenes fijadas de CashPilotClub. Consulta los [requisitos previos de Fleetshare](https://docs.fleetshare.ch/get-started/prerequisits/) si operas directamente una flota que cumpla las condiciones.

## Configuración de Docker { #docker-configuration }

- **Imagen:** `earnfm/earnfm-client`
- **Plataformas:** linux/amd64, linux/arm64, linux/arm/v7

### Variables de entorno { #environment-variables }

| Variable | Etiqueta | Obligatoria | Secreto | Descripción |
|----------|-------|:--------:|:------:|-------------|
| `EARNFM_TOKEN` | API Key | Sí | Sí | Clave de API UUID de app.earn.fm > Account Settings |
