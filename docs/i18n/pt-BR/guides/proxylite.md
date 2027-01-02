---
source_hash: 83dc46050e22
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
| Pagamento mínimo | 1.000 moedas (10 RUB); cartões bielorrussos 30.000 moedas (300 RUB) |
| Frequência de pagamento | Sob solicitação |
| Métodos de pagamento | Sberbank, recarga de celular (Rússia e alguns países da CEI), YooMoney, Visa/Mastercard/Belcard (BY) |

> Confira as opções de saque antes de instalar. Nossa conta (verificada em 2026-12-31, 100 moedas = 1 RUB) mostrou apenas quatro opções: Sberbank (mín. 1.000 moedas / 10 RUB, taxa de 0%, apenas cidadãos da Federação Russa), recarga de celular para Rússia, Belarus, Cazaquistão e alguns países da CEI (mín. 1.000 moedas / 10 RUB; 3.000 moedas / 30 RUB em alguns países da CEI, taxa de 0%), YooMoney (mín. 1.000 moedas / 10 RUB, taxa de 0%, disponível para cidadãos de todos os países) e cartões bielorrussos Visa/MasterCard/Belcard (mín. 30.000 moedas / 300 RUB, taxa de 0% ou 1,5 BYN para bancos além de BNB e BSB, convertido para BYN). A página inicial pública do ProxyLite ainda anuncia PayPal, criptomoedas (Bitcoin) e Payeer e o FAQ cita QIWI, mas nenhuma dessas opções apareceu em nossa conta.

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
