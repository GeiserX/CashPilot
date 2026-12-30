---
source_hash: 208d9e3c84a2
---
# Honeygain { #honeygain }

> **Categoria:** Compartilhamento de largura de banda | **Status:** Ativo
>
> **Site:** [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014)
>
> <small>Link de indicação: o mantenedor do CashPilotClub pode ganhar uma comissão com ele.</small>

> **Aviso: o Honeygain pode suspender sua conta e remover seu saldo.** A [central de ajuda](https://support.honeygain.com/hc/en-us/articles/30688493199516-Why-was-my-account-suspended) diz que um sistema automatizado suspende contas, que o Honeygain não informará qual atividade causou a suspensão e que os créditos são removidos. Em novembro e dezembro de 2026, três avaliadores no [Trustpilot](https://www.trustpilot.com/review/honeygain.com) relataram suspensão ou bloqueio ao tentar sacar. O Honeygain bloqueou nossa própria conta sem aviso em 22 de dezembro de 2026, e [nosso recurso](../research/our-payouts.md#honeygain-account-suspension) ainda estava aberto em 25 de dezembro. Nossos três pagamentos anteriores chegaram.
>
> **Nossa opinião:** não recomendamos o Honeygain. Achamos que uma pessoa deve analisar um caso antes que uma conta e seu saldo sejam perdidos. Se você ainda assim usar, rode um dispositivo por endereço IP, não use VPN nem proxy e saque assim que atingir o mínimo. Veja [Se sua conta for suspensa](#if-your-account-is-suspended).

## Descrição { #description }

Compartilhe sua largura de banda de internet não utilizada e obtenha renda passiva. O Honeygain encaminha tráfego de inteligência web, entrega de conteúdo e pesquisa de mercado pela sua conexão. O Honeygain pode suspender uma conta automaticamente e remover os créditos nela. Leia o guia antes de criar uma conta.

## Estimativas de ganhos { #earning-estimates }

| Métrica | Valor |
|--------|-------|
| Pagamento mínimo | $20 (modo Honeygain / PayPal); $0,50 via JumpTask ($1 no primeiro pagamento) |
| Frequência de pagamento | Sob solicitação |
| Métodos de pagamento | PayPal, cartão-presente, cripto |

> Varia conforme a localização. IPs dos EUA e da UE rendem mais. Máximo de 10 dispositivos por conta.

## Saques { #cashing-out }

Dois modos com mínimos separados. No modo Honeygain, o mínimo é $20 (20.000 créditos), pagos no PayPal pela Tipalti (taxa de cerca de 15%) ou transferidos para o JumpTask. No modo JumpTask, os ganhos acumulam como créditos JumpTask a taxa fixa (1.000 créditos = $1,00) sem taxa de transferência do Honeygain e são sacados pelo GIFQ (`redeem.gifq.com`) como cartões-presente, carteiras pré-pagas ou cripto (Bitcoin, Ethereum, Tron, USDC) a partir de $0,50 ($1 no primeiro pagamento; algumas opções definem um mínimo maior). Uma solicitação de pagamento do Honeygain exige um código de 6 dígitos enviado por e-mail. O primeiro pagamento pelo PayPal fica como "waiting for details" (aguardando dados) até você se cadastrar na Tipalti pelo link enviado por e-mail. Esse link funciona apenas uma vez, portanto abra-o quando puder concluir tudo de uma só vez e estiver com o telefone à mão: depois de definir uma senha, a Tipalti faz você confirmar um número de celular por SMS (os códigos expiram em poucos minutos), depois pede seu nome, endereço, país e data de nascimento, e seu endereço do PayPal. A Tipalti cobra $2,02 por pagamento; escolha USD para evitar sua taxa de conversão de moeda de 1,9% a 3%. O pagamento ocorre em até 2 dias úteis. O saldo sai da sua conta assim que você faz a solicitação, mesmo enquanto o pagamento aguarda a Tipalti. Cada login posterior na Tipalti envia um novo código por SMS, a menos que você marque a opção de lembrar o dispositivo por 30 dias. Em outubro de 2026, a Tipalti não pediu um formulário fiscal a um beneficiário na Espanha.

## Requisitos { #requirements }

| Requisito | Valor |
|-------------|-------|
| IP residencial | Sim |
| Dispositivos por IP | 1 |
| Dispositivos por conta | 10 |
| Largura de banda mínima | Nenhuma |
| GPU necessária | Não |
| Armazenamento mínimo | Nenhum |
| Plataformas compatíveis | Docker, Windows, Macos, Linux, Android |

## Instruções de configuração { #setup-instructions }

### 1. Crie uma conta { #1-create-an-account }

Cadastre-se no [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014).

<small>Link de indicação: o mantenedor do CashPilotClub pode ganhar uma comissão com ele.</small>

### 2. Obtenha suas credenciais { #2-get-your-credentials }

O contêiner entra com o e-mail e a senha da sua conta Honeygain. O coletor de ganhos do CashPilotClub usa esses mesmos dois dados, em **Settings → Earnings collection** (Configurações → Coleta de ganhos).

### 3. Implante com o CashPilotClub { #3-deploy-with-cashpilotclub }

Na interface web do CashPilotClub, abra **Catalog** (Catálogo) e clique em **Add** (Adicionar) na linha do **Honeygain**, ou clique em **+ Add service** (+ Adicionar serviço) na barra superior e escolha-o ali. Informe seu e-mail e sua senha e clique em **Deploy Honeygain** (Implantar Honeygain).

## Quando uma cópia para de receber trabalho { #when-one-copy-stops-getting-work }

Uma cópia do Honeygain pode permanecer conectada e receber quase nenhum tráfego durante dias, enquanto suas outras cópias continuam funcionando. Seu contêiner roda, o log parece normal e seu saldo ainda aumenta com as outras cópias, então nada mais indica o problema.

Se você rodar duas ou mais cópias, o CashPilotClub compara o tráfego enviado por cada uma. Quando uma cópia envia menos de 5% da mediana das outras cópias por 12 horas seguidas, o CashPilotClub alerta você no sino e nas suas notificações. A mediana também precisa ser de pelo menos 10 MB por hora em cada uma dessas horas, para que um período de pouco tráfego em todas as cópias não gere alerta. O alerta desaparece quando a cópia volta a transportar tráfego. O CashPilotClub não reinicia a cópia sozinho. Examine os logs e reinicie-a pelo painel se a interrupção persistir.

## Se sua conta for suspensa { #if-your-account-is-suspended }

O Honeygain aceita recursos. A [página sobre suspensão](https://support.honeygain.com/hc/en-us/articles/30688493199516-Why-was-my-account-suspended) tem o link para o formulário e diz que cada recurso é investigado caso a caso.

Se você estiver na União Europeia, o [RGPD](https://eur-lex.europa.eu/eli/reg/2016/679/oj) também dá direitos que você pode exercer por escrito:

- **Artigo 15** permite pedir uma cópia dos dados pessoais que uma empresa mantém sobre você. Se o artigo 22 se aplicar à decisão, também cobre informações significativas sobre a lógica envolvida.
- **Artigo 22** cobre decisões baseadas unicamente em tratamento automatizado que produzam efeitos jurídicos ou afetem você significativamente de forma semelhante. Há exceções, por exemplo quando um contrato exige a decisão. Nesse caso, você ainda pode pedir a intervenção de uma pessoa, apresentar seu ponto de vista e contestar a decisão.

Se uma conta suspensa se enquadra nesse tipo de decisão depende do caso. Não conhecemos nenhuma autoridade que tenha decidido sobre suspensões do Honeygain. A [política de privacidade](https://www.honeygain.com/privacy-policy/) do Honeygain diz que não toma decisões com efeitos jurídicos baseadas apenas em tratamento automatizado e que atividades sinalizadas por seus algoritmos vão para revisão humana. A central de ajuda diz que o sistema suspende a conta automaticamente. Conferimos ambas as páginas em 25 de dezembro de 2026.

## Configuração do Docker { #docker-configuration }

- **Imagem:** `honeygain/honeygain`
- **Plataformas:** linux/amd64, linux/arm64, linux/arm/v7

### Variáveis de ambiente { #environment-variables }

| Variável | Rótulo | Obrigatória | Secreto | Descrição |
|----------|-------|:--------:|:------:|-------------|
| `HONEYGAIN_EMAIL` | Email | Sim | Não | O e-mail da sua conta Honeygain |
| `HONEYGAIN_PASSWORD` | Password | Sim | Sim | A senha da sua conta Honeygain |
| `HONEYGAIN_DEVICE_NAME` | Device name | Não | Não | Nome exibido no seu painel do Honeygain (padrão: `cashpilot-{hostname}`) |
