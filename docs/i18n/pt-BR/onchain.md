---
source_hash: 4eb0eb15c543
---
# Saldos de pagamento on-chain { #on-chain-payout-balances }

Abra **Payouts** (Pagamentos) para ver o saldo de um endereço de pagamento público. O Bitcoin usa
[mempool.space](https://mempool.space/docs/api/rest) e o Kaspa usa
[api.kaspa.org](https://api.kaspa.org/docs). Ethereum, Polygon e Solana usam
nós RPC públicos. O CashPilotClub consegue ler esses endereços sem chave.

| O que você vê | O que significa |
|---|---|
| Um valor | O explorador informou um saldo. Um zero informado aparece como zero. Passe o mouse sobre o valor para ver a fonte. |
| **Pending** (Pendente) | No Bitcoin, o explorador vê uma alteração não confirmada. Um sinal de mais significa que há fundos chegando. Um sinal de menos significa que fundos estão sendo gastos. O valor confirmado aparece separado. |
| **Could not check** (Não foi possível verificar) | O explorador não respondeu ou enviou dados que o CashPilotClub não conseguiu ler. |
| **Address not valid** (Endereço inválido) | O endereço não passou na verificação de formato. O CashPilotClub pulou a consulta. |
| **Private chain** (Blockchain privada) | Ler um saldo de Monero exige a sua chave de visualização privada. Verifique o saldo na sua carteira. O CashPilotClub nunca pede essa chave a você. |
| Um traço | Não há endereço nem leitor para esta linha, ou a consulta está desativada. Quando uma configuração desativa a consulta, passe o mouse sobre o traço para ver qual. |

O endpoint público do Kaspa informa um único saldo. Ele não fornece um valor
pendente separado.

A coluna on-chain mostra o saldo do endereço neste momento. Ela pode incluir
transferências de outras origens. O saldo não pago do pool mostra o que o pool
ainda guarda para você. Um pagamento do OCEAN pela Lightning não aparece no
saldo on-chain. O saldo também não consegue dizer quais transferências vieram do
seu pool.

## O que chegou ao endereço { #what-arrived-at-the-address }

Abaixo do saldo, cada linha também informa se algo já chegou ao endereço.
Um saldo baixo não prova nada: é exatamente assim que fica quando você movimenta o seu dinheiro.
Por isso, o CashPilotClub lê as transferências recebidas. Isso descreve o endereço.
Só em um caso a página vai além e diz que um pagamento parece atrasado (veja
abaixo).

| O que você vê | O que significa |
|---|---|
| **Transfers have arrived** (Transferências recebidas) | Pelo menos uma transferência de valor chegou ao endereço. Isso não mostra quem a enviou nem quanto ela vale. |
| **Nothing received yet** (Nada recebido ainda) | O explorador listou todo o histórico do endereço e nada jamais chegou. Isso é normal antes de um serviço atingir o seu limite de pagamento, ou para um serviço que só paga quando você solicita. |
| **Receipts not checked** (Recebimentos não verificados) | O explorador falhou, o histórico tem mais de uma página, um pagamento ainda não está confirmado ou nenhum explorador consegue responder por essa blockchain. Passe o mouse para ver o motivo. |

O Bitcoin responde sem chave. Ethereum e Polygon precisam da sua própria
[chave de API do Etherscan](https://etherscan.io/apis) em `CASHPILOT_ETHERSCAN_API_KEY`,
porque nós RPC públicos não conseguem listar transferências. O CashPilotClub não inclui nenhuma chave compartilhada.
O Etherscan passa então a ver quais endereços você consulta, vinculados à sua conta.

No Ethereum e no Polygon, o CashPilotClub lê todas as listas que o Etherscan mantém para o
endereço: transferências de tokens (ERC-20, ERC-721 e ERC-1155), transações comuns e
internas, recompensas de bloco e, no Ethereum, recompensas de uncle e saques de
validadores. Uma transferência do endereço para ele mesmo não conta. Há um crédito
que nenhum explorador lista: um contrato de token pode dar tokens a um endereço enquanto o
contrato está sendo criado, sem registro de transferência. Nenhum serviço paga dessa forma.

O Kaspa mostra apenas "Transfers have arrived" (Transferências recebidas), quando o endereço tem saldo:
não dá para confiar que o explorador público dele liste o histórico completo de um endereço.
O Solana fica sem verificação: um pagamento em token cai em uma conta de token separada que
o histórico do próprio endereço não lista.

Um `CASHPILOT_ONCHAIN_URL_<CHAIN>` vazio também desativa esta verificação para essa
blockchain.

### Quando um pagamento parece atrasado { #when-a-payout-looks-overdue }

Uma linha também pode dizer **payout looks overdue** (pagamento parece atrasado). O CashPilotClub só mostra isso quando
estas quatro condições são verdadeiras:

- O serviço paga por conta própria quando o seu saldo passa de um mínimo, e você não pode
  alterar esse mínimo. Hoje, só o OCEAN é um serviço assim. Um pool em que você escolhe
  o seu próprio limite nunca mostra esse aviso: o saldo dele pode ficar acima do
  mínimo do catálogo sem que nada seja devido.
- Nada jamais chegou ao endereço de pagamento, e o explorador listou todo o
  histórico dele.
- As leituras válidas abrangem pelo menos 7 dias corridos no calendário UTC, contados da
  data da primeira leitura até a data da leitura mais recente. O menor saldo que
  o CashPilotClub leu em cada data ficou acima desse mínimo. Isso exige pelo menos
  8 leituras diárias seguidas. Um dia exatamente no mínimo não
  conta. A leitura mais recente precisa ser de hoje ou de ontem.
- O saldo cresceu durante esses dias. Um saldo que apenas fica parado
  não mostra novos ganhos, então o CashPilotClub não consegue dizer se um pagamento é devido.

O CashPilotClub conta para trás a partir da leitura mais recente. Um dia sem leitura, uma leitura
de outro endereço, uma leitura em outra moeda ou uma queda no saldo
encerra a contagem, e nada antes desse ponto importa. O saldo só cresce
até o dinheiro sair, então, depois de uma queda, a semana recomeça. Só contam as leituras deste próprio servidor:
saldos importados de workers não contam. Leituras de antes de o CashPilotClub registrar
o endereço e o menor saldo do dia também não contam, então o aviso
só pode aparecer depois de uma semana de leituras novas. O mesmo vale depois que você roda uma
versão mais antiga do CashPilotClub com os mesmos dados e depois atualiza de novo: a versão mais antiga
não guarda esses registros, então o CashPilotClub os esquece e recomeça a semana.

Logo antes de mostrar o aviso, o CashPilotClub consulta o explorador de novo e ignora
o cache dele. Um pagamento que chegou há poucos minutos remove o aviso na hora,
e a linha mostra essa resposta mais recente. Se uma nova leitura chegar enquanto o explorador
responde, o CashPilotClub retira o aviso até a próxima verificação. Se a página não conseguir
atualizar os recebimentos, ela retira qualquer aviso até que uma verificação dê certo.

O aviso não se aplica se você tem um acordo de pagamento personalizado com o
serviço, ou se ele paga você pela Lightning: o explorador não vê nenhum dos dois. Fora isso,
ele significa que um pagamento parece devido e não chegou. Verifique o painel do serviço.

## Escolha para onde vai a consulta { #choose-where-the-lookup-goes }

Cada consulta compartilha com o explorador o seu endereço de pagamento público e o IP do servidor da UI.
O explorador pode vincular os endereços que você consulta a partir do mesmo IP.

Defina a URL base no ambiente do contêiner da UI se você roda o seu próprio nó.
Deixe a variável sem definir para usar o padrão. Defina-a com um valor vazio para desativar
a consulta dessa blockchain.

Por exemplo, um override do Compose para o serviço da UI poderia conter:

```yaml
services:
  cashpilot-ui:
    environment:
      CASHPILOT_ONCHAIN_URL_BITCOIN: "http://mempool.local:3006/api"
      CASHPILOT_ONCHAIN_URL_KASPA: ""
```

Use a URL base da API Esplora ou Kaspa ao configurar Bitcoin ou Kaspa.
O endpoint do Bitcoin também fornece a dificuldade da rede e as recompensas de bloco para os
[ganhos esperados](fleet.md#running-costs) de um pool de Bitcoin. Essa leitura precisa de um
backend mempool (a API `/v1/mining` dele); um servidor Esplora simples só responde à
consulta de saldo, e a linha do pool então não mostra nenhum valor esperado.
Para Ethereum, Polygon e Solana, defina as variáveis correspondentes
`CASHPILOT_ONCHAIN_URL_ETHEREUM`, `CASHPILOT_ONCHAIN_URL_POLYGON` ou
`CASHPILOT_ONCHAIN_URL_SOLANA` com a URL RPC de um nó. Use uma URL HTTP ou HTTPS
sem credenciais, query string nem fragmento. Aplique a mudança
recriando o contêiner da UI com o novo ambiente.
