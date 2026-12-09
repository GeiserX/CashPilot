---
source_hash: f6f89c71889f
---
# Honeygain { #honeygain }

> **Categoria:** Compartilhamento de largura de banda | **Status:** Ativo
>
> **Site:** [honeygain.com](https://dashboard.honeygain.com/ref/SERGIB4014)
>
> <small>Link de indicação: o mantenedor do CashPilotClub pode ganhar uma comissão com ele.</small>

## Descrição { #description }

Compartilhe sua largura de banda de internet não utilizada e obtenha renda passiva. O Honeygain encaminha tráfego de inteligência web, entrega de conteúdo e pesquisa de mercado pela sua conexão. É uma das plataformas de compartilhamento de largura de banda mais consolidadas, com mais de 12 milhões de usuários e mais de 1 milhão de pagamentos concluídos.

## Estimativas de ganhos { #earning-estimates }

| Métrica | Valor |
|--------|-------|
| Faixa mensal | $0 - $5 (estimativa) |
| Por | dispositivo |
| Pagamento mínimo | $20 |
| Frequência de pagamento | Sob solicitação |
| Métodos de pagamento | PayPal, cripto |

> Varia conforme a localização. IPs dos EUA e da UE rendem mais. Máximo de 10 dispositivos por conta.

## Saques { #cashing-out }

Mínimo de $20 (20.000 créditos). Há duas opções: PayPal por meio da Tipalti, com taxa de cerca de 15%, ou créditos JumpTask sem taxa, pagos em uma carteira JumpTask. Uma solicitação exige um código de 6 dígitos enviado por e-mail. O primeiro pagamento pelo PayPal fica como "waiting for details" (aguardando dados) até você se cadastrar na Tipalti pelo link enviado por e-mail. Esse link funciona apenas uma vez, portanto abra-o quando puder concluir tudo de uma só vez e estiver com o telefone à mão: depois de definir uma senha, a Tipalti faz você confirmar um número de celular por SMS (os códigos expiram em poucos minutos), depois pede seu nome, endereço, país e data de nascimento, e seu endereço do PayPal. A Tipalti cobra $2,02 por pagamento; escolha USD para evitar sua taxa de conversão de moeda de 1,9% a 3%. O pagamento ocorre em até 2 dias úteis. O saldo sai da sua conta assim que você faz a solicitação, mesmo enquanto o pagamento aguarda a Tipalti. Cada login posterior na Tipalti envia um novo código por SMS, a menos que você marque a opção de lembrar o dispositivo por 30 dias. Em outubro de 2026, a Tipalti não pediu um formulário fiscal a um beneficiário na Espanha.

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

O contêiner entra com o e-mail e a senha que você usa em dashboard.honeygain.com. O coletor de ganhos do CashPilotClub usa esses mesmos dois dados, em **Settings → Earnings collection** (Configurações → Coleta de ganhos).

### 3. Implante com o CashPilotClub { #3-deploy-with-cashpilot }

Na interface web do CashPilotClub, abra **Catalog** (Catálogo) e clique em **Add** (Adicionar) na linha do **Honeygain**, ou clique em **+ Add service** (+ Adicionar serviço) na barra superior e escolha-o ali. Informe seu e-mail e sua senha e clique em **Deploy Honeygain** (Implantar Honeygain).

## Quando uma cópia para de receber trabalho { #when-one-copy-stops-getting-work }

Uma cópia do Honeygain pode permanecer conectada e receber quase nenhum tráfego durante dias, enquanto suas outras cópias continuam funcionando. Seu contêiner roda, o log parece normal e seu saldo ainda aumenta com as outras cópias, então nada mais indica o problema.

Se você rodar duas ou mais cópias, o CashPilotClub compara o tráfego enviado por cada uma. Quando uma cópia envia menos de 5% da mediana das outras cópias por 12 horas seguidas, o CashPilotClub alerta você no sino e nas suas notificações. A mediana também precisa ser de pelo menos 10 MB por hora em cada uma dessas horas, para que um período de pouco tráfego em todas as cópias não gere alerta. O alerta desaparece quando a cópia volta a transportar tráfego. O CashPilotClub não reinicia a cópia sozinho. Examine os logs e reinicie-a pelo painel se a interrupção persistir.

## Configuração do Docker { #docker-configuration }

- **Imagem:** `honeygain/honeygain`
- **Plataformas:** linux/amd64, linux/arm64, linux/arm/v7

### Variáveis de ambiente { #environment-variables }

| Variável | Rótulo | Obrigatória | Secreto | Descrição |
|----------|-------|:--------:|:------:|-------------|
| `HONEYGAIN_EMAIL` | Email | Sim | Não | O e-mail da sua conta Honeygain |
| `HONEYGAIN_PASSWORD` | Password | Sim | Sim | A senha da sua conta Honeygain |
| `HONEYGAIN_DEVICE_NAME` | Device name | Não | Não | Nome exibido no seu painel do Honeygain (padrão: `cashpilot-{hostname}`) |
