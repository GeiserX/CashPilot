---
source_hash: 6ecd980dc2a9
---
# Repocket { #repocket }

> **Categoria:** Compartilhamento de largura de banda | **Status:** Ativo
>
> **Site:** [repocket.com](https://link.repocket.com/b1zM)
>
> <small>Link de indicação: o mantenedor do CashPilotClub pode ganhar uma comissão com ele.</small>

## Descrição { #description }

O Repocket permite obter renda passiva compartilhando sua largura de banda de internet não utilizada. IPs residenciais rendem mais; IPs de VPS/datacenter são aceitos com taxas menores. O contêiner Docker se autentica com o e-mail da sua conta e uma chave de API do painel do Repocket (não com sua senha).

## Estimativas de ganhos { #earning-estimates }

| Métrica | Valor |
|--------|-------|
| Faixa mensal | $0 - $4 (estimativa) |
| Por | dispositivo |
| Pagamento mínimo | $4 ($2 depois do primeiro pagamento) |
| Frequência de pagamento | Sob solicitação |
| Métodos de pagamento | Vale-presente (Tremendous), cripto (USDT na Polygon) |

> IPs residenciais rendem mais. IPs de VPS/datacenter são aceitos, mas com taxas menores.

## Saques { #cashing-out }

O Repocket define o mínimo por conta: $4 antes do primeiro pagamento e $2 depois dele em outubro de 2026, muito abaixo dos $20 que costumava anunciar. Métodos: Tremendous (para seu e-mail) ou USDT na Polygon. Cada solicitação é confirmada por um link enviado por e-mail dentro de 2 horas, e apenas uma solicitação pode ficar pendente por vez. Em outubro de 2026, o Repocket recusou uma solicitação pelo Tremendous com "Please, message support" (Por favor, fale com o suporte), enquanto USDT na Polygon foi processado.

## Requisitos { #requirements }

| Requisito | Valor |
|-------------|-------|
| IP residencial | Sim |
| Dispositivos por conta | O Repocket pode impor limites. Seus termos não estabelecem um teto fixo. |
| Largura de banda mínima | Nenhuma |
| GPU necessária | Não |
| Armazenamento mínimo | Nenhum |
| Plataformas compatíveis | Docker, Windows, Macos, Linux, Android |

## Instruções de configuração { #setup-instructions }

### 1. Crie uma conta { #1-create-an-account }

Cadastre-se no [Repocket](https://link.repocket.com/b1zM).

<small>Link de indicação: o mantenedor do CashPilotClub pode ganhar uma comissão com ele.</small>

### 2. Obtenha sua chave de API { #2-get-your-api-key }

Entre e abra [Bandwidth sharing](https://app.repocket.com/dashboard/share-internet) (Compartilhamento de largura de banda). Copie a **API key** (Chave de API) exibida em **Use this API key with Docker** (Use esta chave de API com o Docker). É esta chave de API, e não a senha da sua conta, que o contêiner Docker usa para se autenticar.

### 3. Implante com o CashPilotClub { #3-deploy-with-cashpilot }

Na interface web do CashPilotClub, abra **Catalog** (Catálogo) e clique em **Add** (Adicionar) na linha do **Repocket**, ou clique em **+ Add service** (+ Adicionar serviço) na barra superior e escolha-o ali. Informe o e-mail da sua conta e a chave de API e clique em **Deploy Repocket** (Implantar Repocket). A chave é um UUID versão 4: oito caracteres hexadecimais, depois três grupos de quatro e depois doze, separados por hífens. O CashPilotClub recusa qualquer outro valor antes de contatar o worker, portanto uma senha colada por engano nunca chega ao contêiner. O coletor de ganhos em **Settings → Earnings collection** (Configurações → Coleta de ganhos) usa um login separado, com o e-mail e a senha da sua conta; ele não configura o contêiner.

### Recupere um contêiner que fica reiniciando { #recover-a-container-that-keeps-restarting }

Um contêiner do Repocket iniciado com uma senha, ou qualquer outro valor incorreto, em `RP_API_KEY` registra um erro 403 `Access denined.` (a grafia é do Repocket), termina, e o Docker o reinicia. Alterar a imagem do CashPilotClub ou reiniciar o contêiner não muda seu ambiente, então a única saída é um novo contêiner:

1. Abra o Repocket no painel e clique em **Remove** (Remover). Nada se perde: o Repocket mantém seu saldo e seus dispositivos do lado dele.
2. Implante o Repocket novamente e informe a chave de API da [página Bandwidth sharing](https://app.repocket.com/dashboard/share-internet). O CashPilotClub agora rejeita o valor antigo registrado, portanto uma reimplantação não pode trazê-lo de volta.
3. Verifique os logs e a contagem de reinicializações do contêiner depois de um minuto para confirmar que ele se conecta.

## Configuração do Docker { #docker-configuration }

- **Imagem:** `repocket/repocket`
- **Plataformas:** linux/amd64, linux/arm64

### Variáveis de ambiente { #environment-variables }

| Variável | Rótulo | Obrigatória | Secreto | Descrição |
|----------|-------|:--------:|:------:|-------------|
| `RP_EMAIL` | Email | Sim | Não | O e-mail da sua conta Repocket |
| `RP_API_KEY` | API Key (UUIDv4, não é sua senha) | Sim | Sim | Sua chave de API do Repocket, da página Bandwidth sharing do painel (não é a senha da sua conta) |
