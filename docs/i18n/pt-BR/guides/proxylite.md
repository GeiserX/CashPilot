---
source_hash: b9821f4054b3
---
# ProxyLite { #proxylite }

> **Categoria:** Compartilhamento de largura de banda | **Status:** Ativo
>
> **Site:** [proxylite.ru](https://proxylite.ru/?r=KMUPRZIZ)
>
> <small>Link de indicação: o mantenedor do CashPilotClub pode ganhar uma comissão com ele.</small>

## Descrição { #description }

O ProxyLite monetiza seu tráfego de internet compartilhando largura de banda com organizações verificadas. Funciona tanto em conexões residenciais quanto em VPS/datacenter. Configuração simples, que exige apenas um ID de usuário do painel. Oferece uma generosa comissão vitalícia de 15% por indicação.

## Estimativas de ganhos { #earning-estimates }

| Métrica | Valor |
|--------|-------|
| Faixa mensal | $0 - $3 (estimativa) |
| Por | dispositivo |
| Pagamento mínimo | $5 |
| Frequência de pagamento | Sob solicitação |
| Métodos de pagamento | Cripto, PayPal |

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

Depois de se cadastrar no passo 1, seu User ID fica visível no painel em `lk.proxylite.ru`. É um ID numérico (por exemplo, `521465`).

### 3. Implante com o CashPilotClub { #3-deploy-with-cashpilot }

Na interface web do CashPilotClub, abra **Catalog** (Catálogo) e clique em **Add** (Adicionar) na linha do **ProxyLite**, ou clique em **+ Add service** (+ Adicionar serviço) na barra superior e escolha-o ali. Cole seu User ID e clique em **Deploy ProxyLite** (Implantar ProxyLite).

## Configuração do Docker { #docker-configuration }

- **Imagem:** `proxylite/proxyservice`
- **Plataformas:** linux/amd64

### Variáveis de ambiente { #environment-variables }

| Variável | Rótulo | Obrigatória | Secreto | Descrição |
|----------|-------|:--------:|:------:|-------------|
| `USER_ID` | User ID | Sim | Não | O ID da sua conta ProxyLite (encontrado no painel em lk.proxylite.ru após o cadastro) |
