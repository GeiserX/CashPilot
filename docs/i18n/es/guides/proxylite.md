---
source_hash: 83dc46050e22
---
# ProxyLite { #proxylite }

> **Categoría:** Compartir ancho de banda | **Estado:** Activo
>
> **Sitio web:** [ProxyLite](https://proxylite.ru/?r=KMUPRZIZ)
>
> <small>Enlace de referido: el mantenedor de CashPilotClub puede ganar una comisión con él.</small>

## Descripción { #description }

ProxyLite monetiza tu tráfico de internet compartiendo ancho de banda con organizaciones verificadas. Funciona tanto con conexiones residenciales como con conexiones de VPS o centros de datos. Su configuración es sencilla y solo requiere un ID de usuario del panel.

## Estimaciones de ganancias { #earning-estimates }

| Métrica | Valor |
|--------|-------|
| Pago mínimo | 1.000 monedas (10 RUB); tarjetas bielorrusas 30.000 monedas (300 RUB) |
| Frecuencia de pago | A solicitud |
| Métodos de pago | Sberbank, recarga móvil (Rusia y algunos países de la CEI), YooMoney, Visa/Mastercard/Belcard (BY) |

> Comprueba las opciones de retiro antes de instalar. Nuestra cuenta (comprobada el 2026-12-31, 100 monedas = 1 RUB) mostró solo cuatro opciones: Sberbank (mín. 1.000 monedas / 10 RUB, 0% comisión, solo ciudadanos de la Federación Rusa), recargas móviles para Rusia, Bielorrusia, Kazajistán y algunos países de la CEI (mín. 1.000 monedas / 10 RUB; 3.000 monedas / 30 RUB en algunos países de la CEI, 0% comisión), YooMoney (mín. 1.000 monedas / 10 RUB, 0% comisión, disponible para ciudadanos de todos los países) y tarjetas bielorrusas Visa/MasterCard/Belcard (mín. 30.000 monedas / 300 RUB, 0% comisión o 1,5 BYN en bancos distintos de BNB y BSB, convertido a BYN). La portada pública de ProxyLite sigue anunciando PayPal, criptomonedas (Bitcoin) y Payeer y sus preguntas frecuentes mencionan QIWI, pero ninguna apareció en nuestra cuenta.

> Las IP residenciales generan más ganancias. Se aceptan conexiones de VPS y centros de datos con tarifas más bajas.

## Requisitos { #requirements }

| Requisito | Valor |
|-------------|-------|
| IP residencial | No |
| Ancho de banda mínimo | Ninguno |
| GPU necesaria | No |
| Almacenamiento mínimo | Ninguno |
| Plataformas compatibles | Docker, Windows, Linux |

## Instrucciones de configuración { #setup-instructions }

### 1. Crea una cuenta { #1-create-an-account }

Regístrate en [ProxyLite](https://proxylite.ru/?r=KMUPRZIZ). Abre el enlace y después inicia sesión con Google o VK en el sitio, en la misma ventana del navegador y antes de instalar la aplicación, para que se conserve el referido.

<small>Enlace de referido: el mantenedor de CashPilotClub puede ganar una comisión con él.</small>

### 2. Obtén tus credenciales { #2-get-your-credentials }

Después de registrarte en el paso 1, tu User ID (ID de usuario) aparece en tu panel de ProxyLite. Es un ID numérico (p. ej., `521465`).

### 3. Despliega con CashPilotClub { #3-deploy-with-cashpilotclub }

En la interfaz web de CashPilotClub, abre **Catalog** (Catálogo) y haz clic en **Add** (Añadir) en la fila de **ProxyLite**, o haz clic en **+ Add service** (Añadir servicio) en la barra superior y selecciónalo ahí. Pega tu User ID y haz clic en **Deploy ProxyLite** (Desplegar ProxyLite).

## Configuración de Docker { #docker-configuration }

- **Imagen:** `proxylite/proxyservice`
- **Plataformas:** linux/amd64

### Variables de entorno { #environment-variables }

| Variable | Etiqueta | Obligatoria | Secreto | Descripción |
|----------|-------|:--------:|:------:|-------------|
| `USER_ID` | User ID | Sí | No | El ID de tu cuenta de ProxyLite (aparece en tu panel de ProxyLite después del registro) |
