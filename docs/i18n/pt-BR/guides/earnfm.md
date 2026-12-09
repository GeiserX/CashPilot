---
source_hash: 2f856c71e097
---
# Earn.fm { #earnfm }

> **Categoria:** Compartilhamento de largura de banda | **Status:** Ativo
>
> **Site:** [earn.fm](https://earn.fm/ref/GEISYB91)
>
> <small>Link de indicação: o mantenedor do CashPilotClub pode ganhar uma comissão com ele.</small>

## Descrição { #description }

O Earn.fm paga você por compartilhar sua largura de banda de internet. A autenticação usa uma chave de API UUID do painel. Imagem Docker leve, com implantação simples.

## Estimativas de ganhos { #earning-estimates }

| Métrica | Valor |
|--------|-------|
| Faixa mensal | $0 - $3 (estimativa) |
| Por | dispositivo |
| Pagamento mínimo | $15 |
| Frequência de pagamento | Sob solicitação |
| Métodos de pagamento | Cripto, PayPal, vale-presente, banco |

> Plataforma relativamente nova. Os ganhos variam conforme a localização e a disponibilidade de largura de banda.

## Saques { #cashing-out }

Mínimo de $15. Métodos: USDT na BEP20 ou Polygon (taxa de $1) ou TRC20 (taxa de $3), PayPal, vales-presente da Amazon ou do Starbucks a partir de $15, ou transferência bancária a partir de $1.000 com as taxas de transferência deduzidas. Antes do primeiro pagamento, você preenche um perfil de cobrança (nome legal e endereço), usado nos recibos de pagamento.

## Requisitos { #requirements }

| Requisito | Valor |
|-------------|-------|
| IP residencial | Preferencial; VPS/datacenter permitido |
| Dispositivos por IP | 1 |
| Largura de banda mínima | Nenhuma |
| GPU necessária | Não |
| Armazenamento mínimo | Nenhum |
| Plataformas compatíveis | Docker, Linux |

## Instruções de configuração { #setup-instructions }

### 1. Crie uma conta { #1-create-an-account }

Cadastre-se no [Earn.fm](https://earn.fm/ref/GEISYB91).

<small>Link de indicação: o mantenedor do CashPilotClub pode ganhar uma comissão com ele.</small>

### 2. Obtenha sua chave de API { #2-get-your-api-key }

Depois de se cadastrar, acesse [app.earn.fm](https://app.earn.fm) > Account Settings e copie sua chave de API UUID.

### 3. Implante com o CashPilotClub { #3-deploy-with-cashpilot }

Na interface web do CashPilotClub, abra **Catalog** (Catálogo) e clique em **Add** (Adicionar) na linha do **Earn.fm**, ou clique em **+ Add service** (+ Adicionar serviço) na barra superior e escolha-o ali. Cole sua chave de API e clique em **Deploy Earn.fm** (Implantar Earn.fm).

A chave de API apenas executa o cliente. Para ver seu saldo no painel do CashPilotClub, adicione seu e-mail e sua senha do Earn.fm em **Settings → Earnings collection** (Configurações → Coleta de ganhos).

## Operadores de frota (Fleetshare) { #fleet-operators-fleetshare }

O Earn.fm também oferece um nível de fornecedor chamado **Fleetshare** para frotas maiores. O Fleetshare não está listado como serviço no catálogo do CashPilotClub: exige aprovação manual da equipe, KYC on-line e um contrato de fornecedor assinado, e sua imagem de contêiner usa a rede do host e baixa o Watchtower, o que entra em conflito com os padrões de isolamento de rede e imagens fixadas do CashPilotClub. Consulte os [pré-requisitos do Fleetshare](https://docs.fleetshare.ch/get-started/prerequisits/) se você opera diretamente uma frota que atenda aos requisitos.

## Configuração do Docker { #docker-configuration }

- **Imagem:** `earnfm/earnfm-client`
- **Plataformas:** linux/amd64, linux/arm64, linux/arm/v7

### Variáveis de ambiente { #environment-variables }

| Variável | Rótulo | Obrigatória | Secreto | Descrição |
|----------|-------|:--------:|:------:|-------------|
| `EARNFM_TOKEN` | API Key | Sim | Sim | Chave de API UUID de app.earn.fm > Account Settings |
