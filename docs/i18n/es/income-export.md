---
source_hash: 8828d57ffd74
---
# Exportación de ingresos para impuestos { #income-export-for-taxes }

Abre **Payouts** (Pagos), busca **Income for taxes** (Ingresos para impuestos) y elige un rango de fechas, una moneda y un formato. **This year** (Este año) llega hasta hoy, y **Last year** (El año pasado) cubre el año natural anterior. Deja las fechas en blanco para exportar todo el historial disponible hasta hoy. CashPilotClub usa fechas en UTC e incluye los dos extremos del rango.

**Format** (Formato) tiene tres opciones:

- **CashPilotClub CSV (all rows)** (CSV de CashPilotClub, todas las filas). Todas las filas ganadas, devengadas y de pago, con las columnas que se describen más abajo.
- **Koinly universal: payouts (cash basis)** (Koinly universal: pagos, criterio de caja). Un archivo que Koinly importa tal cual. Tiene una fila por cada pago confirmado. Consulta [Archivo de Koinly](#koinly-file).
- **Koinly universal: earnings (accrual basis)** (Koinly universal: ganancias, criterio de devengo). El mismo formato de Koinly, con los ingresos ganados y devengados sumados por cada mes UTC terminado.

Esta exportación no es asesoramiento fiscal. Registra lo que vio CashPilotClub. Las normas fiscales del lugar donde declaras deciden qué debes declarar y cuándo.

CashPilotClub borra las lecturas de ganancias 400 días después de registrarlas. Conserva la última lectura antigua de cada servicio para poder medir el siguiente aumento. El CSV usa el historial que queda, así que un año pasado puede contener solo una parte de sus ingresos ganados o devengados.

## El recordatorio anual { #the-yearly-reminder }

Del 1 al 31 de enero, CashPilotClub recuerda a los propietarios que descarguen la exportación de ingresos del año natural anterior. El recordatorio aparece en la campana del panel principal si CashPilotClub tiene una lectura superior a cero o un pago confirmado de ese año. Incluye un enlace a la exportación y otro a esta página. CashPilotClub envía como máximo una notificación en enero, fuera de las horas de silencio configuradas en **Ajustes** > **Notificaciones**. Por defecto, las horas de silencio van de las 21:00 a las 09:00. Si la notificación sigue pendiente al comenzar febrero, caduca.

En enero, el año anterior ya ha terminado y sus lecturas siguen dentro del periodo de conservación de 400 días. CashPilotClub empieza a borrar las lecturas más antiguas a principios de febrero. Descarga la exportación en enero y guarda el archivo para cuando presentes la declaración de impuestos.

**Dismiss** (Descartar) oculta el recordatorio hasta el próximo enero.

## Elige un criterio contable { #choose-an-accounting-basis }

- **Criterio de caja.** Usa las filas de pago. Registran el dinero que el servicio te pagó. CashPilotClub incluye solo los pagos confirmados.
- **Criterio de devengo.** Usa las filas ganadas y devengadas. Las filas ganadas muestran crédito que puedes retirar según las condiciones del servicio. Las filas devengadas muestran crédito no pagado del pool que puede que el pool no llegue a pagar nunca.

Usa un solo criterio para los mismos ingresos. Sumar las filas de pago a las filas ganadas y devengadas puede contar dos veces el mismo dinero. Comprueba qué criterio se aplica a tu declaración.

## Columnas del CSV { #csv-columns }

| Columna | Significado |
|---|---|
| date | Día UTC de la lectura posterior o del pago. Un pago usa la fecha que introdujiste o el día en que CashPilotClub lo detectó. |
| period_start | Día UTC de la lectura anterior de este servicio y esta fuente. En blanco en los pagos. Un hueco entre lecturas significa que el importe cubre todo el intervalo. |
| kind | earned (ganado), accrued (devengado) o payout (pago). |
| service | ID del servicio en CashPilotClub. |
| coin | Código de la moneda o del token tal como lo registró CashPilotClub. |
| amount | Importe en esa moneda o ese token. |
| usd_rate | Número de dólares estadounidenses por unidad de coin. |
| usd_value | Importe valorado en dólares estadounidenses. |
| local_currency | Moneda fiat que elegiste para la exportación. |
| local_rate | Unidades de la moneda que elegiste por cada dólar estadounidense. |
| local_value | Importe valorado en la moneda que elegiste. |
| method | Método de pago, si se registró. |

Una valoración en blanco significa que el tipo de cambio no estaba disponible. El importe nativo sigue presente. CashPilotClub omite los puntos internos, como los puntos de Grass, en las lecturas de ganancias. La primera lectura de cada fuente da un saldo inicial. Las filas posteriores registran aumentos, así que el CSV puede empezar después de la lectura más antigua del rango elegido.

Si más de una fuente lee la misma cuenta, el CSV puede contar esos ingresos más de una vez.

El tipo en USD viene de la lectura posterior o del registro del pago. Cuando CashPilotClub completa a posteriori el precio de una lectura, usa el precio de CoinGecko a las 00:00 UTC de ese día. Para convertir de USD a la moneda que elegiste, CashPilot Club usa el tipo diario más reciente en el día de la fila o antes desde Frankfurter v2: tipos de referencia del BCE siempre que el BCE cubra la moneda y el rango de fechas, y los tipos institucionales combinados de Frankfurter para el resto de monedas fiduciarias ISO-4217 en circulación. Esto cubre los fines de semana, los festivos y los días en que un proveedor aún no ha publicado su tipo. [Tipos diarios de Frankfurter](https://frankfurter.dev/)

CashPilot Club admite las 155 monedas fiduciarias ISO-4217 en circulación que ofrece Frankfurter v2 (excluyendo tokens cripto, metales e IMF SDR). [Monedas compatibles](https://api.frankfurter.dev/v2/currencies)

Elige USD si tu moneda no está en esa lista o si Frankfurter no está disponible.

## Archivo de Koinly { #koinly-file }

Los dos formatos de Koinly usan la plantilla Universal de Koinly. Koinly lee las columnas por su nombre. [Plantilla Universal de Koinly](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency,Fee Amount,Fee Currency,Net Worth Amount,Net Worth Currency,Tag,Description,TxHash
2025-11-17 12:00:00,,,8,MYST,,,1.84,EUR,other income,CashPilot: mysterium payout via crypto,
2025-11-18 12:00:00,,,12.5,USD,,,11.5,EUR,other income,CashPilot: honeygain payout via paypal,
2025-12-01 12:00:00,,,0.0001,BTC,,,,,mining,CashPilot: ocean payout via wallet,
```

El ejemplo usa importes inventados.

| Columna | Lo que escribe CashPilotClub |
|---|---|
| Date | Hora UTC con el formato YYYY-MM-DD HH:mm:ss. Un pago conserva la hora registrada. Un pago que introdujiste a mano tiene la hora 12:00:00. Una fila mensual de ganancias usa el último día de su mes a las 00:00:00. |
| Sent Amount, Sent Currency | En blanco. Los ingresos son un depósito, así que solo se rellena el lado Received. |
| Received Amount, Received Currency | El importe y la moneda tal como los registró CashPilotClub. |
| Fee Amount, Fee Currency | En blanco. CashPilotClub no registra comisiones. |
| Net Worth Amount, Net Worth Currency | El valor en la moneda que elegiste. Si falta ese tipo de cambio, el valor está en USD. Las dos quedan en blanco cuando la moneda no tenía precio, y entonces Koinly usa su propio precio. Una fila mensual tiene valor solo cuando todas las lecturas que incluye tienen un valor en la misma moneda. |
| Tag | mining para los servicios de minería, reward para los servicios DePIN y other income para los servicios de ancho de banda, almacenamiento y cómputo. Koinly cuenta los tres como ingresos. |
| Description | `CashPilot:`, el ID del servicio y el método de pago o el mes que cubre la fila, de su primer a su último día. |
| TxHash | En blanco. CashPilotClub no registra hashes de transacción. |

Koinly fija el precio de un informe fiscal según el número de transacciones de un año fiscal: hasta 100, 1000, 3000 o 10 000. [Planes fiscales de Koinly](https://support.koinly.io/en/articles/9856841-tax-plans) Las lecturas de ganancias llegan aproximadamente una vez al día por cada servicio, así que con una fila por lectura, 10 servicios suman unas 3650 filas al año. Por eso, el archivo de devengo tiene una fila por cada mes, servicio, moneda y tipo: unas 120 filas al año para 10 servicios. Cada lectura recibe el valor de su propio día antes de que CashPilotClub la sume al mes. Por tanto, cuando todas las lecturas tienen valor, el valor total del mes es el mismo que en el CSV de CashPilotClub. El precio que se paga es la fecha: Koinly ve llegar las monedas el último día del mes. Usa el CSV de CashPilotClub si debes declarar cada cobro en su propio día.

El archivo de devengo contiene solo meses UTC completos y terminados, así que una fila mensual normalmente no cambia después de importarla:

- El rango se ajusta a los límites de mes. El inicio retrocede al día 1 de su mes y el final avanza al último día de su mes.
- El mes en curso queda fuera hasta que termina, porque la lectura de hoy aún cambia. Vuelve a exportar cuando termine el mes para añadirlo.
- Un mes también queda fuera si el borrado a los 400 días puede eliminar una de sus lecturas. **Income for taxes** (Ingresos para impuestos) muestra qué meses contiene el archivo antes de que lo descargues.
- Una exportación posterior repite la fecha, la moneda y el importe de cada fila, así que Koinly la omite como duplicada. [Detección de duplicados de Koinly](https://support.koinly.io/en/articles/9789363-how-duplicate-detection-works-in-koinly) Un Net Worth en blanco puede recibir un valor más tarde, cuando CashPilotClub completa un precio que faltaba. Koinly conserva la fila que importaste primero.
- Un mes terminado aún puede cambiar. Cuando emparejas CashPilotClub Desktop, este envía lecturas anteriores, y CashPilotClub puede completar más tarde un precio que faltaba. Después de emparejar un cliente, o cuando el total de un mes no coincide con Koinly, descarga primero la nueva exportación y confirma que aún contiene ese mes (los meses más antiguos que superan el periodo de conservación quedan fuera). Después, elimina de forma permanente en Koinly las filas de CashPilotClub de ese mes antes de importar el nuevo archivo. Una eliminación normal solo tacha la fila. Entonces Koinly omite la misma fila del nuevo archivo como duplicada, y esos ingresos faltan. [Koinly: eliminar y eliminar de forma permanente transacciones](https://support.koinly.io/en/articles/9650438-deleting-and-permanently-deleting-transactions)

Si el rango no contiene ningún mes terminado, CashPilotClub rechaza la exportación y explica por qué.

El archivo de caja tiene una fila por cada pago confirmado. Los pagos suelen ser muchos menos que las lecturas, así que el criterio de caja es el que deja el número de transacciones más bajo. Úsalo si tu declaración lo permite.

Si vuelves a crear un pago ya importado y su fila se eliminó de forma permanente en Koinly, vuelve a importarlo desde la nueva exportación. En los demás casos, compara las filas completas, incluidas las columnas Description y Tag. Si coinciden, conserva o restaura la fila original. Si difieren, comprueba que el pago corregido figure en la nueva exportación. A continuación, elimina de forma permanente la fila anterior de Koinly antes de importar el pago corregido. Una eliminación normal puede impedir la importación si solo cambia la valoración.

Cada archivo de Koinly usa un único criterio contable. El archivo de caja contiene los pagos y el de devengo contiene los ingresos. No importes ambos archivos en la misma cuenta de Koinly. Si varias fuentes leen la misma cuenta de un proveedor, revisa si el archivo de devengo cuenta algún ingreso dos veces.

Antes de importar el archivo de caja, usa el identificador del servicio en la columna Description para localizar los pagos a billeteras que Koinly ya sincroniza. Asocia cada pago a un depósito sincronizado distinto. Compara la fecha y la hora en UTC, la moneda y el importe. Si la correspondencia no está clara, Koinly muestra una transferencia o el importe depositado es distinto, conserva la fila del CSV y concilia los registros antes de importar.

Si un pago que coincide tiene un Net Worth Amount en el CSV, compara ese importe y su moneda con la valoración del depósito sincronizado. Si la valoración del depósito falta o es distinta y quieres usar la del CSV, introduce el valor total exportado del depósito en la moneda indicada en el CSV. [Ajustar la valoración en Koinly](https://support.koinly.io/en/articles/9490067-market-prices-for-xyz-are-missing)

Antes de quitar una fila que coincida del CSV, etiqueta el depósito sincronizado en Koinly y comprueba que figure como ingreso. Después, quita del CSV solo las filas que coincidan. Si ya importaste ese pago en Koinly, elimina allí la fila duplicada de CashPilotClub.

Koinly puede rechazar una etiqueta en un depósito fiat, como un pago en USD a PayPal. En ese caso no cuenta esa fila como ingreso. Revisa el informe de ingresos de Koinly y toma los ingresos fiat del CSV de CashPilotClub si Koinly los deja fuera.

Importa el archivo en una billetera de Koinly como archivo CSV personalizado. ¿Aún no tienes cuenta de Koinly? Puedes registrarte con el [enlace de referido](https://koinly.io/?via=FFF185D5) de CashPilotClub (no te cuesta nada; Koinly paga al proyecto una comisión por los planes de pago).

## Importar en otra herramienta { #import-into-another-tool }

Convierte el CSV al formato de la herramienta antes de importarlo. Primero elige las filas de tu criterio contable. Omite las filas de pago de una billetera que la herramienta ya sincroniza.

### rotki { #rotki }

Usa Generic Events con estas cabeceras.

```csv
Type,Location,Currency,Amount,Fee,Fee Currency,Description,Timestamp
```

Pon Type en Income y Location en external. rotki también acepta Deposit, Withdrawal, Loss, Spend y Staking cuando esos tipos describen un evento. Asigna coin a Currency, amount a Amount y service a Description. Usa el identificador de activo de rotki cuando sea distinto del código de la moneda. Convierte date a una marca de tiempo Unix en UTC, en milisegundos. Deja en blanco los dos campos de comisión. [rotki Generic Events](https://docs.rotki.com/usage-guides/history/import-data#rotki-generic-events-import)

### Koinly { #koinly }

Elige un formato de Koinly en **Format** (Formato). Consulta [Archivo de Koinly](#koinly-file). Si prefieres asignar a mano las columnas del CSV de CashPilotClub, usa las columnas obligatorias de la plantilla Universal.

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency
```

Da a Date el formato YYYY-MM-DD HH:mm:ss en UTC. Rellena Received Amount con amount y Received Currency con coin. Deja en blanco los dos campos Sent. Para los valores conocidos, asigna local_value y local_currency a las columnas opcionales Net Worth Amount y Net Worth Currency. Usa la columna Tag para mining o reward cuando corresponda. Description y TxHash son opcionales. [Plantilla Universal de Koinly](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

¿Aún no tienes cuenta de Koinly? Puedes registrarte con el [enlace de referido](https://koinly.io/?via=FFF185D5) de CashPilotClub (no te cuesta nada; Koinly paga al proyecto una comisión por los planes de pago).

### CoinTracking { #cointracking }

Convierte las filas de ingresos al formato CSV normal de CoinTracking. El Custom Importer exige campos de operación en los dos lados, y una fila de ingresos solo tiene el lado de compra. [Requisitos del Custom Importer de CoinTracking](https://cointracking.freshdesk.com/en/support/solutions/articles/29000032507)

```csv
"Type","Buy Amount","Buy Currency","Sell Amount","Sell Currency","Fee","Fee Currency","Exchange","Trade-Group","Comment","Date"
"Income","8","MYST","","","","","","","mysterium","17.11.2025 00:00:00"
```

Pon Type en Income o Mining según corresponda. Asigna amount a Buy Amount, coin a Buy Currency y service a Comment. Deja en blanco los campos Sell. Da a Date el formato DD.MM.YYYY HH:MM:SS. La exportación da el día en UTC, así que usa 00:00:00 como hora. Usa las etiquetas de tipo del idioma de tu cuenta. [Formato CSV normal de CoinTracking](https://cointracking.freshdesk.com/en/support/solutions/articles/29000038366-how-can-i-import-2gether-csv-data-into-cointracking-)

¿Aún no tienes cuenta de CoinTracking? Este enlace de registro te da un 10 % de descuento en todos los planes de pago: <https://cointracking.info?ref=G962413>. Enlace de referido: CashPilotClub puede recibir una comisión, sin coste adicional para ti.
