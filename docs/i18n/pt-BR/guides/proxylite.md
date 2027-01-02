---
source_hash: 2613f24ce585
---
# ProxyLite { #proxylite }

> **Categoria:** Compartilhamento de largura de banda | **Status:** Ativo
>
> **Site:** [ProxyLite](https://proxylite.ru/?r=KMUPRZIZ)
>
> <small>Link de indicação: o mantenedor do CashPilotClub pode ganhar uma comissão com ele.</small>

## Descrição { #description }

O ProxyLite monetiza seu tráfego de internet compartilhando largura de banda com organizações verificadas. Funciona tanto em conexões residenciais quanto em VPS/datacenter. Configuração simples, que exige apenas um ID de usuário do painel.

## Estimativas de ganhos { #earning-estimates }

| Métrica | Valor |
|--------|-------|
| Pagamento mínimo | — |
| Frequência de pagamento | Sob solicitação |
| Métodos de pagamento | Sberbank, recarga de celular (Rússia e alguns países da CEI), YooMoney, Visa/Mastercard/Belcard (BY) |

> Confira as opções de saque antes de instalar. A lista vem de uma única conta, sem opção de PayPal ou criptomoedas. O valor mínimo não foi confirmado. Recarga de celular — Rússia e alguns países da CEI.

> IPs residenciais rendem mais. Conexões de VPS/datacenter são aceitas com taxas menores.

## Requisitos { #requirements }

| Requisito | Valor |
|-------------|-------|
| IP residencial | Não |
| Largura de banda mínima | Nenhuma |
| GPU necessária | Não |
| Armazenamento mínimo | Nenhum |
| Plataformas compatíveis | Docker, Windows, Linux |

## Instruções de configuração { #setup-instructions }

### 1. Crie uma conta { #1-create-an-account }

Cadastre-se no [ProxyLite](https://proxylite.ru/?r=KMUPRZIZ). Abra o link e depois entre com Google ou VK no site, na mesma janela do navegador, antes de instalar o app, para que a indicação seja mantida.

<small>Link de indicação: o mantenedor do CashPilotClub pode ganhar uma comissão com ele.</small>

### 2. Obtenha suas credenciais { #2-get-your-credentials }

Depois de se cadastrar no passo 1, seu User ID fica visível no seu painel do ProxyLite. É um ID numérico (por exemplo, `521465`).

### 3. Implante com o CashPilotClub { #3-deploy-with-cashpilotclub }

Na interface web do CashPilotClub, abra **Catalog** (Catálogo) e clique em **Add** (Adicionar) na linha do **ProxyLite**, ou clique em **+ Add service** (+ Adicionar serviço) na barra superior e escolha-o ali. Cole seu User ID e clique em **Deploy ProxyLite** (Implantar ProxyLite).

## Configuração do Docker { #docker-configuration }

- **Imagem:** `proxylite/proxyservice`
- **Plataformas:** linux/amd64

### Variáveis de ambiente { #environment-variables }

| Variável | Rótulo | Obrigatória | Secreto | Descrição |
|----------|-------|:--------:|:------:|-------------|
| `USER_ID` | User ID | Sim | Não | O ID da sua conta ProxyLite (exibido no seu painel do ProxyLite após o cadastro) |
