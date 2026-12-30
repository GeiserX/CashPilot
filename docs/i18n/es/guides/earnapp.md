---
source_hash: ea0673c5d2ac
---
# EarnApp { #earnapp }

> **Categoría:** Compartir ancho de banda | **Estado:** Activo
>
> **Sitio web:** [EarnApp](https://earnapp.com/i/TSMD9wSm)
>
> <small>Enlace de referido: el mantenedor de CashPilotClub puede ganar una comisión con él.</small>

!!! danger "EarnApp prohíbe la forma en que CashPilotClub lo ejecuta: lee esto primero"

    El centro de ayuda de EarnApp indica: **«La instalación de EarnApp en máquinas virtuales
    (VM), contenedores de Docker o servicios de alojamiento está estrictamente prohibida».**
    Menciona los **servidores personales o domésticos** y **«cualquier dispositivo utilizado con fines
    comerciales o de monetización»** como entornos prohibidos, y señala que la penalización es
    la **cancelación de tu cuenta sin previo aviso** y la anulación de los **pagos pendientes**.

    CashPilotClub despliega todos los servicios como contenedores de Docker, normalmente en un
    servidor doméstico. **Desplegar EarnApp mediante CashPilotClub implica aceptar ese riesgo
    de forma consciente.** Esta guía se conserva para que la decisión sea informada, no para
    ocultar el riesgo detrás de un enlace de registro.

    EarnApp sí es compatible con ordenadores de escritorio, portátiles, teléfonos y Raspberry Pi
    convencionales mediante su propio instalador. Si quieres ganar con él, esa es la vía que no
    pone en riesgo tu cuenta y tu saldo, y CashPilotClub no puede gestionarla.

## Descripción { #description }

EarnApp, de Bright Data, te permite vender el ancho de banda que no utilizas para obtener ingresos pasivos. Bright Data es la red de proxy más grande del mundo y proporciona recolección de datos a empresas de Fortune 500.

## Estimaciones de ganancias { #earning-estimates }

| Métrica | Valor |
|--------|-------|
| Pago mínimo | $10 |
| Frecuencia de pago | A solicitud (canje automático disponible: PayPal, mínimo de $10; Wise, mínimo de $10; Amazon, mínimo de $50) |
| Métodos de pago | PayPal, tarjeta regalo de Amazon, Wise |

> Depende mucho de la ubicación. Las IP de EE. UU. y la UE son las que más ganancias generan. Las ganancias aumentan con el ancho de banda consumido.

## Retirar fondos { #cashing-out }

Activa el canje automático una sola vez y EarnApp pagará por sí mismo cada vez que el saldo alcance el mínimo del método: PayPal $10, Wise $10, Amazon $50. Los pagos por PayPal llegan de Bright Data Ltd. En octubre de 2026, un pago por PayPal llegó aproximadamente un 2 % por debajo del saldo canjeado.

## Requisitos { #requirements }

| Requisito | Valor |
|-------------|-------|
| IP residencial | Sí |
| Dispositivos por cuenta | 15 |
| Ancho de banda mínimo | Ninguno |
| GPU necesaria | No |
| Almacenamiento mínimo | Ninguno |
| Plataformas compatibles | Docker, Windows, Macos, Linux, Android |

## Instrucciones de configuración { #setup-instructions }

### 1. Crea una cuenta { #1-create-an-account }

Regístrate en [EarnApp](https://earnapp.com/i/TSMD9wSm).

<small>Enlace de referido: el mantenedor de CashPilotClub puede ganar una comisión con él.</small>

### 2. Genera un UUID de nodo { #2-make-a-node-uuid }

Cada dispositivo necesita su propio UUID: `sdk-node-` seguido de 32 caracteres hexadecimales en minúsculas. Genera uno con:

```sh
echo sdk-node-$(head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \n')
```

Usa un UUID nuevo en cada máquina. Dos contenedores con el mismo UUID cuentan como un solo dispositivo.

### 3. Despliega con CashPilotClub { #3-deploy-with-cashpilotclub }

En la interfaz web de CashPilotClub, abre **Catalog** (Catálogo) y haz clic en **Add** (Añadir) en la fila de **EarnApp**, o haz clic en **+ Add service** (Añadir servicio) en la barra superior y selecciónalo ahí. Pega el UUID en **Node UUID** (UUID del nodo) y haz clic en **Deploy EarnApp** (Desplegar EarnApp).

### 4. Vincula el dispositivo a tu cuenta { #4-link-the-device-to-your-account }

Este paso es fácil de pasar por alto y, si lo haces, te cuesta dinero. Un nodo que nunca se vincula
sigue ejecutándose y transportando tráfico, pero EarnApp abona lo que gana al dispositivo, no a
ti. Tu saldo no cambia, así que parece que el nodo no genera ninguna ganancia.

Después de desplegar, CashPilotClub muestra el enlace del dispositivo en el resultado del despliegue.
También lo encuentras en el registro del contenedor (`docker logs cashpilot-earnapp`).
Una copia con proxy tiene su propio UUID y se ejecuta como `cashpilot-earnapp-p<proxy id>`, así que
su enlace está en el registro de ese contenedor (`docker logs cashpilot-earnapp-p<proxy id>`).
Docker guarda cada registro desde el arranque del contenedor, así que el enlace sigue ahí
cuando el resultado del despliegue ya no se ve.
Abre el enlace una vez por cada dispositivo con la sesión de EarnApp iniciada. La página debería
indicar «Device successfully linked».

Para comprobarlo, abre **Passive income** (Ingresos pasivos) en el panel de EarnApp. Todos los dispositivos que ejecutes deberían aparecer en
la lista. Si falta alguno, aún no está vinculado. No pasa nada por vincularlo más tarde: lo que haya ganado
mientras no estaba vinculado pasa a tu saldo cuando lo vinculas. Uno de nuestros propios nodos estuvo sin vincular durante
95 días y, al vincularlo, se añadieron de una vez las ganancias de todo ese período.

Vuelve a vincularlo siempre que vuelvas a desplegarlo con un UUID nuevo. Si el nuevo despliegue conserva el UUID, no necesita nada más.

## Configuración de Docker { #docker-configuration }

- **Imagen:** `drumsergio/cashpilot-earnapp:1.665.73-r3`, la imagen propia de CashPilotClub
- **Plataformas:** linux/amd64, linux/arm64, linux/arm/v7

La imagen no contiene código de Bright Data. En el primer arranque descarga la compilación fijada de EarnApp
desde la CDN de Bright Data, comprueba su sha256 y la guarda en caché en el volumen `earnapp-data`, por lo que
el primer arranque necesita que esa CDN sea accesible. `EARNAPP_UUID` debe ser `sdk-node-` seguido de 32
caracteres hexadecimales en minúsculas, que es lo que muestra `earnapp showid`. Si `earnapp run` termina, la
imagen lo reinicia dentro del mismo contenedor y lo indica en el registro: el contenedor en sí
sigue ejecutándose. EarnApp nunca devuelve memoria y su consumo crece con el tráfico, así que la imagen también
reinicia `earnapp run` cuando utiliza tres cuartas partes del límite de memoria del contenedor: 192 MB
con el límite de 256 MB que establece CashPilotClub. Un dispositivo migrado desde `fazalfarhan01/earnapp:lite` conserva su
UUID y su volumen.

Hay una excepción a la fijación: la CDN de Bright Data solo conserva la compilación que su instalador ofrece ese día.
Si la compilación fijada ya no está y el volumen no contiene ninguna copia en caché, la imagen ejecuta la compilación que
indica el instalador, comprobada únicamente con el archivo `.sha256` sin firmar de la propia CDN, y registra
que lo ha hecho en cada arranque. Una copia en caché de la compilación fijada se comprueba con la fijación en cada arranque. Consulta la sección Upgrades de
https://github.com/GeiserX/CashPilot/blob/main/images/earnapp/README.md

Si necesitas otra imagen, indícala en el cuadro **Advanced** (Avanzado) del formulario de despliegue. En el caso de `venatum/earnapp`,
solo funciona la etiqueta `lite`: `venatum/earnapp` (`latest`) y `venatum/earnapp:debian` arrancan
systemd y necesitan un contenedor privilegiado, así que CashPilotClub los rechaza, igual que rechaza cualquier imagen
que arranque un sistema init.

### Variables de entorno { #environment-variables }

| Variable | Etiqueta | Obligatoria | Secreto | Descripción |
|----------|-------|:--------:|:------:|-------------|
| `EARNAPP_UUID` | Node UUID | Sí | No | El ID de tu nodo de EarnApp: sdk-node- seguido de 32 caracteres hexadecimales en minúsculas, como lo muestra 'earnapp showid' |
