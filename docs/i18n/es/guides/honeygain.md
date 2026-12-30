---
source_hash: 208d9e3c84a2
---
# Honeygain { #honeygain }

> **Categoría:** Compartir ancho de banda | **Estado:** Activo
>
> **Sitio web:** [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014)
>
> <small>Enlace de referido: el mantenedor de CashPilotClub puede ganar una comisión con él.</small>

> **Advertencia: Honeygain puede suspender tu cuenta y eliminar tu saldo.** Su [centro de ayuda](https://support.honeygain.com/hc/en-us/articles/30688493199516-Why-was-my-account-suspended) dice que un sistema automatizado suspende cuentas, que Honeygain no dirá qué actividad lo causó y que los créditos se eliminan. En noviembre y diciembre de 2026, tres usuarios en [Trustpilot](https://www.trustpilot.com/review/honeygain.com) informaron de una suspensión o bloqueo al intentar retirar. Honeygain bloqueó nuestra propia cuenta sin aviso el 22 de diciembre de 2026, y [nuestra apelación](../research/our-payouts.md#honeygain-account-suspension) seguía abierta el 25 de diciembre. Nuestros tres pagos anteriores sí llegaron.
>
> **Nuestra opinión:** no recomendamos Honeygain. Creemos que una persona debería revisar un caso antes de que se pierdan una cuenta y su saldo. Si aun así lo usas, ejecuta un dispositivo por dirección IP, no uses VPN ni proxy y retira en cuanto alcances el mínimo. Consulta [Si suspenden tu cuenta](#if-your-account-is-suspended).

## Descripción { #description }

Comparte tu ancho de banda de internet sin usar y obtén ingresos pasivos. Honeygain dirige por tu conexión tráfico de inteligencia web, distribución de contenidos y estudios de mercado. Honeygain puede suspender una cuenta automáticamente y eliminar los créditos que contiene. Lee la guía antes de registrarte.

## Estimaciones de ganancias { #earning-estimates }

| Métrica | Valor |
|--------|-------|
| Pago mínimo | $20 (modo Honeygain / PayPal); $0,50 mediante JumpTask ($1 primer pago) |
| Frecuencia de pago | A solicitud |
| Métodos de pago | PayPal, tarjeta regalo, cripto |

> Varía según la ubicación. Las IP de EE. UU. y la UE generan más ganancias. Máximo de 10 dispositivos por cuenta.

## Retirar fondos { #cashing-out }

Dos modos con mínimos separados. En el modo Honeygain, el mínimo es de $20 (20 000 créditos), pagados a PayPal a través de Tipalti (comisión de aproximadamente el 15 %) o transferidos a JumpTask. En el modo JumpTask, las ganancias se acumulan como créditos de JumpTask a tasa fija (1 000 créditos = $1,00) sin comisión de transferencia de Honeygain y se retiran mediante GIFQ (`redeem.gifq.com`) como tarjetas regalo, carteras prepago o cripto (Bitcoin, Ethereum, Tron, USDC) desde $0,50 ($1 para el primer pago; algunas opciones fijan un mínimo mayor). Una solicitud de pago de Honeygain necesita un código de 6 dígitos enviado por correo electrónico. El primer pago por PayPal permanece «waiting for details» hasta que te registras en Tipalti desde el enlace que te envían por correo. Ese enlace solo funciona una vez, así que ábrelo cuando puedas terminar el proceso de una sola vez y tengas el teléfono a mano: después de configurar una contraseña, Tipalti te hace confirmar un número de móvil por SMS (los códigos caducan en pocos minutos), luego te pide tu nombre, dirección, país y fecha de nacimiento, y tu dirección de PayPal. Tipalti cobra $2.02 por pago; elige USD para evitar su comisión de conversión de divisa del 1.9-3 %. El pago llega en un plazo de 2 días laborables. El saldo sale de tu cuenta en cuanto lo solicitas, incluso mientras el pago espera a Tipalti. Cada inicio de sesión posterior en Tipalti envía un nuevo código por SMS, salvo que marques la opción de recordar el dispositivo durante 30 días. En octubre de 2026, Tipalti no pidió ningún formulario fiscal a un beneficiario en España.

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

El contenedor inicia sesión con el correo electrónico y la contraseña de tu cuenta de Honeygain. El recolector de ganancias de CashPilotClub usa esos mismos dos datos, en **Settings → Earnings collection** (Ajustes → Recolección de ganancias).

### 3. Despliega con CashPilotClub { #3-deploy-with-cashpilotclub }

En la interfaz web de CashPilotClub, abre **Catalog** (Catálogo) y haz clic en **Add** (Añadir) en la fila de **Honeygain**, o haz clic en **+ Add service** (Añadir servicio) en la barra superior y selecciónalo ahí. Introduce tu correo electrónico y contraseña y haz clic en **Deploy Honeygain** (Desplegar Honeygain).

## Cuando una copia deja de recibir trabajo { #when-one-copy-stops-getting-work }

Una copia de Honeygain puede seguir conectada y recibir casi ningún tráfico durante días mientras tus otras copias continúan funcionando. Su contenedor se ejecuta, su registro parece normal y tu saldo sigue creciendo gracias a las otras copias, así que nada más lo indica.

Si ejecutas dos o más copias, CashPilotClub compara el tráfico que envía cada una. Cuando una copia envía menos del 5 % de la mediana de las otras copias durante 12 horas seguidas, CashPilotClub te avisa en la campana y en tus notificaciones. La mediana también debe ser de al menos 10 MB por hora en cada una de esas horas, de modo que un período de poca actividad en todas las copias no genera ninguna alerta. La alerta desaparece cuando la copia vuelve a transportar tráfico. CashPilotClub no reinicia la copia por sí mismo. Revisa sus registros y reiníciala desde el panel si la interrupción continúa.

## Si suspenden tu cuenta { #if-your-account-is-suspended }

Honeygain acepta apelaciones. Su [página sobre suspensiones](https://support.honeygain.com/hc/en-us/articles/30688493199516-Why-was-my-account-suspended) enlaza al formulario y dice que cada apelación se investiga caso por caso.

Si estás en la Unión Europea, el [RGPD](https://eur-lex.europa.eu/eli/reg/2016/679/oj) también te otorga derechos que puedes ejercer por escrito:

- **Artículo 15** te permite pedir una copia de los datos personales que una empresa guarda sobre ti. Si el artículo 22 aplica a la decisión, también cubre información significativa sobre la lógica aplicada.
- **Artículo 22** cubre las decisiones basadas únicamente en el tratamiento automatizado que produzcan efectos jurídicos en ti o te afecten significativamente de modo similar. Tiene excepciones, por ejemplo cuando un contrato necesita la decisión. En ese caso sigues pudiendo pedir que intervenga una persona, expresar tu punto de vista e impugnar la decisión.

Que una cuenta suspendida cuente como una decisión de ese tipo depende del caso. No conocemos ninguna autoridad que se haya pronunciado sobre las suspensiones de Honeygain. La [política de privacidad](https://www.honeygain.com/privacy-policy/) de Honeygain dice que no toma decisiones con efectos jurídicos basadas únicamente en tratamiento automatizado y que la actividad que marcan sus algoritmos pasa a revisión humana. Su centro de ayuda dice que el sistema suspende la cuenta automáticamente. Comprobamos ambas páginas el 25 de diciembre de 2026.

## Configuración de Docker { #docker-configuration }

- **Imagen:** `honeygain/honeygain`
- **Plataformas:** linux/amd64, linux/arm64, linux/arm/v7

### Variables de entorno { #environment-variables }

| Variable | Etiqueta | Obligatoria | Secreto | Descripción |
|----------|-------|:--------:|:------:|-------------|
| `HONEYGAIN_EMAIL` | Email | Sí | No | El correo electrónico de tu cuenta de Honeygain |
| `HONEYGAIN_PASSWORD` | Password | Sí | Sí | La contraseña de tu cuenta de Honeygain |
| `HONEYGAIN_DEVICE_NAME` | Device name | No | No | Nombre que se muestra en tu panel de Honeygain (por defecto: `cashpilot-{hostname}`) |
