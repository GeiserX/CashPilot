---
source_hash: 8dce62a2140c
---
# Exportação de renda para impostos { #income-export-for-taxes }

Abra **Payouts** (Pagamentos), encontre **Income for taxes** (Renda para impostos) e selecione um intervalo de datas, uma moeda e um formato. **This year** (Este ano) vai até hoje, e **Last year** (Ano passado) cobre o ano-calendário anterior. Deixe as datas em branco para exportar o histórico disponível até hoje. O CashPilot usa datas em UTC e inclui as duas pontas do intervalo.

**Format** (Formato) tem três opções:

- **CashPilot CSV (all rows).** (CSV do CashPilot, todas as linhas) Todas as linhas earned, accrued e payout, com as colunas abaixo.
- **Koinly universal: payouts (cash basis).** (Koinly universal: pagamentos, regime de caixa) Um arquivo que o Koinly importa como está. Ele tem uma linha por pagamento confirmado. Veja [Arquivo do Koinly](#koinly-file).
- **Koinly universal: earnings (accrual basis).** (Koinly universal: ganhos, regime de competência) O mesmo formato do Koinly, com a renda ganha e acumulada somada por mês UTC encerrado.

Esta exportação não é aconselhamento tributário. Ela registra o que o CashPilot viu. As regras tributárias do lugar onde você declara decidem o que você deve declarar e quando.

O CashPilot apaga as leituras de ganhos 400 dias depois de registrá-las. Ele mantém a última leitura mais antiga de cada serviço, para poder medir o próximo aumento. O CSV usa o histórico que resta, então um ano passado pode conter só parte da renda ganha ou acumulada dele.

## O lembrete anual { #the-yearly-reminder }

De 1º de dezembro a 31 de janeiro, o CashPilot lembra os proprietários de baixar a exportação. O lembrete aparece no sino do painel, com links para a exportação e para esta página. Seus canais de notificação o recebem uma vez em dezembro e outra em janeiro, fora do horário de silêncio definido em **Configurações** > **Notificações**. Por padrão, o horário de silêncio vai das 21:00 às 09:00. O lembrete só aparece se o CashPilot tiver uma leitura acima de zero ou um pagamento confirmado para aquele ano.

- **Em dezembro** ele diz que o ano está prestes a fechar. A maioria dos países tributa o
  ano-calendário, entre eles a Espanha.
- **Em janeiro** o ano está completo. Também é o último mês em que o ano inteiro
  ainda está aqui: as leituras são apagadas depois de 400 dias, então os primeiros dias do
  ano começam a sumir no início de fevereiro. A declaração costuma vir depois, por
  exemplo de abril a junho na Espanha, então baixe o ano em janeiro e guarde o
  arquivo.

**Dismiss** (Dispensar) em dezembro o oculta até 1º de janeiro, quando ele aparece mais uma vez para
o ano completo. **Dismiss** (Dispensar) em janeiro o oculta até o próximo dezembro.

## Escolha um regime contábil { #choose-an-accounting-basis }

- **Regime de caixa.** Use as linhas de payout. Elas registram o dinheiro que o serviço pagou. O CashPilot inclui apenas pagamentos confirmados.
- **Regime de competência.** Use as linhas earned e accrued. As linhas earned mostram crédito que você pode sacar nas condições do serviço. As linhas accrued mostram crédito não pago do pool, que o pool pode nunca pagar.

Use um único regime para a mesma renda. Somar as linhas de payout às linhas earned e accrued pode contar o mesmo dinheiro duas vezes. Verifique qual regime se aplica à sua declaração.

## Colunas do CSV { #csv-columns }

| Coluna | Significado |
|---|---|
| date | Dia em UTC da leitura mais recente ou do pagamento. Um pagamento usa a data que você informou ou o dia em que o CashPilot o detectou. |
| period_start | Dia em UTC da leitura anterior deste serviço e desta fonte. Em branco para pagamentos. Um intervalo entre leituras significa que o valor cobre o período inteiro. |
| kind | earned, accrued ou payout. |
| service | ID do serviço no CashPilot. |
| coin | Código da moeda ou do token conforme registrado pelo CashPilot. |
| amount | Valor nessa moeda ou nesse token. |
| usd_rate | Quantidade de dólares americanos por unidade de coin. |
| usd_value | Valor em dólares americanos. |
| local_currency | Moeda fiduciária que você selecionou para a exportação. |
| local_rate | Unidades da moeda selecionada por dólar americano. |
| local_value | Valor na moeda selecionada. |
| method | Método de pagamento, se registrado. |

Uma avaliação em branco significa que a cotação não estava disponível. O valor nativo continua presente. O CashPilot ignora pontos internos, como os pontos da Grass, nas leituras de ganhos. A primeira leitura de cada fonte fornece um saldo de abertura. As linhas seguintes registram aumentos, então o CSV pode começar depois da leitura mais antiga do intervalo selecionado.

Se mais de uma fonte lê a mesma conta, o CSV pode contar essa renda mais de uma vez.

A cotação em USD vem da leitura mais recente ou do registro do pagamento. Quando o CashPilot preenche retroativamente o preço de uma leitura, ele usa o preço do CoinGecko às 00:00 UTC daquele dia. O CashPilot usa a taxa de referência do BCE mais recente na data da linha ou antes dela para converter USD para a moeda selecionada. Isso cobre fins de semana, feriados e dias em que o BCE ainda não publicou a taxa. [Taxas diárias do Frankfurter](https://frankfurter.dev/v1/)

O Frankfurter lista estas moedas para a exportação. [Moedas suportadas](https://api.frankfurter.dev/v1/currencies)

- AUD, BRL, CAD, CHF, CNY, CZK, DKK, EUR, GBP, HKD, HUF, IDR, ILS, INR e ISK.
- JPY, KRW, MXN, MYR, NOK, NZD, PHP, PLN, RON, SEK, SGD, THB, TRY, USD e ZAR.

Escolha USD se a sua moeda estiver fora dessa lista ou se o Frankfurter estiver indisponível.

## Arquivo do Koinly { #koinly-file }

Os dois formatos do Koinly usam o template Universal do Koinly. O Koinly lê as colunas pelo nome. [Template Universal do Koinly](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency,Fee Amount,Fee Currency,Net Worth Amount,Net Worth Currency,Tag,Description,TxHash
2025-11-17 12:00:00,,,8,MYST,,,1.84,EUR,other income,CashPilot: mysterium payout via crypto,
2025-11-18 12:00:00,,,12.5,USD,,,11.5,EUR,other income,CashPilot: honeygain payout via paypal,
2025-12-01 12:00:00,,,0.0001,BTC,,,,,mining,CashPilot: ocean payout via wallet,
```

O exemplo usa valores inventados.

| Coluna | O que o CashPilot escreve |
|---|---|
| Date | Horário em UTC no formato YYYY-MM-DD HH:mm:ss. Um pagamento mantém o horário registrado. Um pagamento que você informou manualmente fica com 12:00:00. Uma linha mensal de ganhos usa o último dia do mês dela às 00:00:00. |
| Sent Amount, Sent Currency | Em branco. A renda é um depósito, então só o lado Received é preenchido. |
| Received Amount, Received Currency | O valor e a moeda conforme registrada pelo CashPilot. |
| Fee Amount, Fee Currency | Em branco. O CashPilot não registra taxas. |
| Net Worth Amount, Net Worth Currency | O valor na moeda que você selecionou. Se essa cotação estiver faltando, o valor fica em USD. Os dois ficam em branco quando a moeda não tinha preço, e então o Koinly usa o próprio preço. Uma linha mensal só tem valor quando todas as leituras dela têm valor na mesma moeda. |
| Tag | mining para serviços de mineração, reward para serviços DePIN e other income para serviços de largura de banda, armazenamento e computação. O Koinly conta os três como renda. |
| Description | CashPilot, o ID do serviço e o método de pagamento ou o mês que a linha cobre, do primeiro ao último dia dele. |
| TxHash | Em branco. O CashPilot não registra hashes de transação. |

O Koinly cobra um relatório fiscal pelo número de transações em um ano fiscal: até 100, 1.000, 3.000 ou 10.000. [Planos fiscais do Koinly](https://support.koinly.io/en/articles/9856841-tax-plans) As leituras de ganhos chegam cerca de uma vez por dia para cada serviço, então uma linha por leitura leva 10 serviços a cerca de 3.650 linhas por ano. Por isso, o arquivo de competência tem uma linha para cada mês, serviço, moeda e tipo: cerca de 120 linhas por ano para 10 serviços. Cada leitura recebe o valor do próprio dia antes de o CashPilot somá-la ao mês. Quando todas as leituras têm valor, o valor total do mês é, portanto, o mesmo do CSV do CashPilot. O custo é a data: o Koinly vê as moedas chegarem no último dia do mês. Use o CSV do CashPilot se você precisa declarar cada recebimento no próprio dia.

O arquivo de competência contém apenas meses UTC inteiros e encerrados, então uma linha mensal normalmente continua igual depois que você a importa:

- O intervalo se ajusta aos limites dos meses. O início recua para o dia 1º do mês dele, e o fim avança para o último dia do mês dele.
- O mês atual fica de fora até terminar, porque a leitura de hoje ainda muda. Exporte de novo depois que o mês terminar para incluí-lo.
- Um mês também fica de fora se a exclusão de 400 dias puder remover uma das leituras dele. **Income for taxes** (Renda para impostos) mostra quais meses o arquivo contém antes de você baixá-lo.
- Uma exportação posterior repete a data, a moeda e o valor de cada linha, então o Koinly a ignora como duplicata. [Detecção de duplicatas do Koinly](https://support.koinly.io/en/articles/9789363-how-duplicate-detection-works-in-koinly) Um Net Worth em branco pode receber um valor mais tarde, quando o CashPilot preenche um preço que faltava. O Koinly mantém a linha que você importou primeiro.
- Um mês encerrado ainda pode mudar. Quando você pareia o CashPilot Desktop, ele envia leituras anteriores, e o CashPilot pode preencher um preço que faltava mais tarde. Depois de parear um cliente, ou quando o total de um mês for diferente do Koinly, baixe primeiro a nova exportação e confirme que ela ainda contém esse mês (meses mais antigos que o período de retenção ficam de fora). Depois, exclua permanentemente as linhas do CashPilot desse mês no Koinly antes de importar o novo arquivo. Uma exclusão normal só risca a linha. O Koinly então ignora a mesma linha do novo arquivo como duplicata, e essa renda fica faltando. [Koinly: excluir e excluir permanentemente transações](https://support.koinly.io/en/articles/9650438-deleting-and-permanently-deleting-transactions)

Se o intervalo não contém nenhum mês encerrado, o CashPilot recusa a exportação e diz o motivo.

O arquivo de caixa tem uma linha para cada pagamento confirmado. Os pagamentos costumam ser bem menos numerosos que as leituras, então o regime de caixa mantém o número de transações o mais baixo possível. Use-o se a sua declaração permitir.

Se você recriar um pagamento já importado e a linha tiver sido excluída permanentemente no Koinly, importe o pagamento de novo usando a nova exportação. Se a linha original ainda existir, compare as duas linhas por completo, incluindo as colunas Description e Tag. Se forem iguais, mantenha ou restaure a linha original. Se forem diferentes, confirme que o pagamento corrigido aparece na nova exportação. Depois, exclua permanentemente a linha antiga do Koinly antes de importar a substituta. A exclusão comum pode bloquear a importação se apenas a avaliação mudar.

Cada arquivo do Koinly usa um regime contábil. O arquivo do regime de caixa contém pagamentos, enquanto o do regime de competência contém ganhos. Não importe os dois arquivos na mesma conta do Koinly. Se várias fontes lerem a mesma conta de um provedor, confira se o arquivo do regime de competência contabiliza algum ganho duas vezes.

Antes de importar o arquivo do regime de caixa, use o ID do serviço na coluna Description para encontrar pagamentos para carteiras que o Koinly já sincroniza. Associe cada pagamento a um depósito sincronizado distinto. Compare a data e a hora em UTC, a moeda e o valor. Se a correspondência for incerta, o Koinly mostrar uma transferência ou o valor depositado for diferente, mantenha a linha do CSV e concilie os registros antes de importar.

Se o CSV incluir um Net Worth Amount para um pagamento correspondente, compare esse valor e a moeda com a avaliação do depósito sincronizado. Se o valor estiver ausente ou for diferente e você quiser usar a avaliação do CSV, informe o valor total do depósito na moeda indicada no CSV. [Definir o valor no Koinly](https://support.koinly.io/en/articles/9490067-market-prices-for-xyz-are-missing)

Antes de remover uma linha correspondente do CSV, adicione uma tag ao depósito sincronizado no Koinly e confira se ele aparece como receita. Depois, remova apenas as linhas correspondentes do CSV. Se você já importou esse pagamento no Koinly, exclua lá a linha duplicada do CashPilot.

O Koinly pode recusar uma tag em um depósito em moeda fiduciária, como um pagamento em USD para o PayPal. Nesse caso, ele não conta essa linha como renda. Confira o relatório de renda do Koinly e use a renda em moeda fiduciária do CSV do CashPilot se o Koinly a deixar de fora.

Importe o arquivo em uma carteira do Koinly como um arquivo CSV personalizado. Ainda não tem conta no Koinly? Você pode se cadastrar pelo [link de indicação](https://koinly.io/?via=FFF185D5) do CashPilot (não custa nada para você; o Koinly paga ao projeto uma comissão nos planos pagos) ou ir diretamente para [koinly.io](https://koinly.io).

## Importar em outra ferramenta { #import-into-another-tool }

Converta o CSV para o formato da ferramenta antes de importar. Primeiro escolha as linhas do seu regime contábil. Pule as linhas de payout de uma carteira que a ferramenta já sincroniza.

### rotki { #rotki }

Use Generic Events com estes cabeçalhos.

```csv
Type,Location,Currency,Amount,Fee,Fee Currency,Description,Timestamp
```

Defina Type como Income e Location como external. O rotki também aceita Deposit, Withdrawal, Loss, Spend e Staking quando esses tipos descrevem um evento. Mapeie coin para Currency, amount para Amount e service para Description. Use o identificador de ativo do rotki quando ele for diferente do código da moeda. Converta date em um timestamp Unix em UTC, em milissegundos. Deixe os dois campos de taxa em branco. [rotki Generic Events](https://docs.rotki.com/usage-guides/history/import-data#rotki-generic-events-import)

### Koinly { #koinly }

Escolha um formato do Koinly em **Format** (Formato). Veja [Arquivo do Koinly](#koinly-file). Para mapear o CSV do CashPilot manualmente, use as colunas obrigatórias do template Universal.

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency
```

Formate Date como YYYY-MM-DD HH:mm:ss em UTC. Preencha Received Amount com amount e Received Currency com coin. Deixe os dois campos Sent em branco. Para os valores conhecidos, mapeie local_value e local_currency para os campos opcionais Net Worth Amount e Net Worth Currency. Use a coluna Tag para mining ou reward quando for o caso. Description e TxHash são opcionais. [Template Universal do Koinly](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

Ainda não tem conta no Koinly? Você pode se cadastrar pelo [link de indicação](https://koinly.io/?via=FFF185D5) do CashPilot (não custa nada para você; o Koinly paga ao projeto uma comissão nos planos pagos) ou ir diretamente para [koinly.io](https://koinly.io).

### CoinTracking { #cointracking }

Converta as linhas de renda para o formato CSV regular do CoinTracking. O Custom Importer exige campos de negociação dos dois lados, e uma linha de renda só tem o lado da compra. [Requisitos do Custom Importer do CoinTracking](https://cointracking.freshdesk.com/en/support/solutions/articles/29000032507)

```csv
"Type","Buy Amount","Buy Currency","Sell Amount","Sell Currency","Fee","Fee Currency","Exchange","Trade-Group","Comment","Date"
"Income","8","MYST","","","","","","","mysterium","17.11.2025 00:00:00"
```

Defina Type como Income ou Mining, conforme o caso. Mapeie amount para Buy Amount, coin para Buy Currency e service para Comment. Deixe os campos Sell em branco. Formate Date como DD.MM.YYYY HH:MM:SS. A exportação fornece o dia em UTC, então use 00:00:00 como horário. Use os rótulos de tipo do idioma da sua conta. [Formato CSV regular do CoinTracking](https://cointracking.freshdesk.com/en/support/solutions/articles/29000038366-how-can-i-import-2gether-csv-data-into-cointracking-)

Ainda não tem conta no CoinTracking? Este link de cadastro dá 10% de desconto em todos os planos pagos: https://cointracking.info?ref=G962413. É um link de indicação. O CoinTracking paga ao projeto CashPilot 20% do que você pagar, e isso não custa mais para você.
