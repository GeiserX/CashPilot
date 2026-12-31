---
source_hash: 4eb0eb15c543
---
# Saldos de pago on-chain { #on-chain-payout-balances }

Abre **Payouts** (Pagos) para ver el saldo de una dirección de pago pública. Bitcoin usa
[mempool.space](https://mempool.space/docs/api/rest) y Kaspa usa
[api.kaspa.org](https://api.kaspa.org/docs). Ethereum, Polygon y Solana usan
nodos RPC públicos. CashPilotClub puede leer estas direcciones sin ninguna clave.

| Lo que ves | Qué significa |
|---|---|
| Un importe | El explorador informó de un saldo. Un cero informado aparece como cero. Pasa el cursor sobre el importe para ver la fuente. |
| Pending (pendiente) | En Bitcoin, el explorador ve un cambio sin confirmar. Un signo más significa que llegan fondos. Un signo menos significa que se están gastando fondos. El importe confirmado se muestra aparte. |
| Could not check (no se pudo comprobar) | El explorador no respondió o envió datos que CashPilotClub no pudo leer. |
| Address not valid (dirección no válida) | La dirección no pasó una comprobación de formato. CashPilotClub no hizo la consulta. |
| Private chain (cadena privada) | Para leer un saldo de Monero hace falta tu clave privada de visualización. Comprueba el saldo en tu billetera. CashPilotClub nunca te pide esta clave. |
| Un guion | No hay dirección ni lector para esta fila, o la consulta está desactivada. Cuando un ajuste desactiva la consulta, pasa el cursor sobre el guion para ver cuál. |

El endpoint público de Kaspa informa de un solo saldo. No da un importe
pendiente aparte.

La columna on-chain muestra el saldo que tiene la dirección en este momento. Puede incluir
transferencias de otras fuentes. El saldo no pagado del pool muestra lo que el pool
todavía guarda para ti. Un pago de OCEAN por Lightning no aparece en el
saldo on-chain. El saldo tampoco puede decirte qué transferencias vinieron de
tu pool.

## Lo que llegó a la dirección { #what-arrived-at-the-address }

Debajo del saldo, cada fila indica además si alguna vez ha llegado algo a la
dirección. Un saldo bajo no demuestra nada: es lo que se ve cuando mueves tu dinero.
Por eso CashPilotClub lee en su lugar las transferencias entrantes. Esto describe la dirección.
Solo en un caso la página va más allá y dice que un pago parece atrasado (ver
más abajo).

| Lo que ves | Qué significa |
|---|---|
| Transfers have arrived (han llegado transferencias) | Al menos una transferencia de valor llegó a la dirección. No muestra quién la envió ni cuánto vale. |
| Nothing received yet (aún no se ha recibido nada) | El explorador listó todo el historial de la dirección y nunca llegó nada. Es normal antes de que un servicio alcance tu umbral de pago, o con un servicio que solo paga cuando lo pides. |
| Receipts not checked (recepciones sin comprobar) | El explorador falló, el historial ocupa más de una página, un pago sigue sin confirmar o ningún explorador puede responder para esta cadena. Pasa el cursor para ver el motivo. |

Bitcoin responde sin clave. Ethereum y Polygon necesitan tu propia
[clave de API de Etherscan](https://etherscan.io/apis) en `CASHPILOT_ETHERSCAN_API_KEY`,
porque los nodos RPC públicos no pueden listar transferencias. CashPilotClub no incluye ninguna clave compartida.
Etherscan ve entonces qué direcciones consultas, vinculadas a tu cuenta.

En Ethereum y Polygon, CashPilotClub lee todas las listas que Etherscan guarda para la
dirección: transferencias de tokens (ERC-20, ERC-721 y ERC-1155), transacciones normales
e internas, recompensas por bloque y, en Ethereum, recompensas por uncle y retiros de
validadores. Una transferencia de la dirección a sí misma no cuenta. Hay un abono que
ningún explorador lista: un contrato de token puede dar tokens a una dirección mientras
se crea el contrato, sin registro de transferencia. Ningún servicio paga de esa forma.

Kaspa solo muestra "Transfers have arrived" (han llegado transferencias), cuando la dirección tiene saldo:
no se puede confiar en que su explorador público liste el historial completo de una dirección.
Solana queda sin comprobar: un pago en tokens llega a una cuenta de token aparte que
el propio historial de la dirección no lista.

Un `CASHPILOT_ONCHAIN_URL_<CHAIN>` vacío también desactiva esta comprobación para esa
cadena.

### Cuando un pago parece atrasado { #when-a-payout-looks-overdue }

Una fila también puede decir **payout looks overdue** (el pago parece atrasado). CashPilotClub lo muestra solo cuando se cumplen
las cuatro condiciones siguientes:

- El servicio paga por sí solo cuando tu saldo supera un mínimo, y no puedes
  cambiar ese mínimo. Hoy solo OCEAN es un servicio así. Un pool en el que eliges
  tu propio umbral nunca muestra este aviso: su saldo puede quedarse por encima del
  mínimo del catálogo sin que se deba nada.
- Nunca ha llegado nada a la dirección de pago, y el explorador listó todo su
  historial.
- Las lecturas que cuentan abarcan al menos 7 días naturales (UTC), medidos desde
  la fecha de la primera lectura hasta la fecha de la más reciente. El saldo más bajo
  que CashPilotClub leyó en cada fecha estuvo por encima de ese mínimo. Para eso hacen falta al menos
  8 lecturas diarias seguidas. Un día justo en el mínimo no
  cuenta. La lectura más reciente debe ser de hoy o de ayer.
- El saldo creció durante esos días. Un saldo que solo se mantiene igual no
  muestra ganancias nuevas, así que CashPilotClub no puede saber si se debe un pago.

CashPilotClub cuenta hacia atrás desde la lectura más reciente. Un día sin lectura, una lectura
de otra dirección, una lectura en otra moneda o una bajada del saldo
cortan la cuenta, y nada de lo anterior a ese punto importa. El saldo solo crece
hasta que sale dinero, así que tras una bajada la semana vuelve a empezar. Solo cuentan las lecturas propias de este servidor:
los saldos importados de los workers no. Tampoco cuentan las lecturas de antes de que CashPilotClub registrara
la dirección y el saldo más bajo del día, así que el aviso
solo puede aparecer tras una semana de lecturas nuevas. Lo mismo ocurre si ejecutas una
versión anterior de CashPilotClub con los mismos datos y luego vuelves a actualizar: la versión anterior
no guarda estos registros, así que CashPilotClub los olvida y vuelve a empezar la semana.

Justo antes de mostrar el aviso, CashPilotClub vuelve a consultar al explorador y omite
su caché. Un pago que llegó hace unos minutos quita el aviso al instante,
y la fila muestra esa respuesta más reciente. Si llega una lectura nueva mientras el explorador
responde, CashPilotClub retira el aviso hasta la siguiente comprobación. Si la página no puede
actualizar las recepciones, retira cualquier aviso hasta que una comprobación tenga éxito.

El aviso no se aplica si tienes un acuerdo de pago personalizado con el
servicio, o si te paga por Lightning: el explorador no ve ninguna de las dos cosas. En los demás casos,
significa que un pago parece vencido y no ha llegado. Consulta el panel del servicio.

## Elige adónde va la consulta { #choose-where-the-lookup-goes }

Cada consulta comparte con el explorador tu dirección de pago pública y la IP del servidor de la UI.
El explorador puede relacionar las direcciones que consultas desde la misma IP.

Configura la URL base en el entorno del contenedor de la UI si tienes tu propio nodo.
Deja la variable sin configurar para usar la predeterminada. Ponle un valor vacío para desactivar
la consulta de esa cadena.

Por ejemplo, un override de Compose para el servicio de la UI podría contener:

```yaml
services:
  cashpilot-ui:
    environment:
      CASHPILOT_ONCHAIN_URL_BITCOIN: "http://mempool.local:3006/api"
      CASHPILOT_ONCHAIN_URL_KASPA: ""
```

Usa la URL base de la API de Esplora o de Kaspa al configurar Bitcoin o Kaspa.
El endpoint de Bitcoin también da la dificultad de la red y las recompensas por bloque para las
[ganancias esperadas](fleet.md#running-costs) de un pool de Bitcoin. Esa lectura necesita un
backend de mempool (su API `/v1/mining`); un servidor Esplora sin más solo responde a la
consulta del saldo, y entonces la fila del pool no muestra ningún importe esperado.
Para Ethereum, Polygon y Solana, pon en las variables correspondientes
`CASHPILOT_ONCHAIN_URL_ETHEREUM`, `CASHPILOT_ONCHAIN_URL_POLYGON` o
`CASHPILOT_ONCHAIN_URL_SOLANA` la URL RPC de un nodo. Usa una URL HTTP o HTTPS
sin credenciales, sin query string y sin fragmento. Aplica el cambio
volviendo a crear el contenedor de la UI con el nuevo entorno.
