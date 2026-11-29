# Etapa 02.2 — Estabilização da política adaptativa de memória

Em 28/11/2026, na `main` local sobre `90bfc49`, a política de economia de memória passou a ser experimental e opt-in. O runtime lê `VICTORY_ADAPTIVE_MEMORY` na primeira consulta do processo. Variável ausente ou `0` seleciona a política convencional. Somente `1` ativa a adaptativa. A verificação de transferências obrigatórias vale nos dois modos. As instruções de ativação por ausência da variável nos relatórios anteriores descrevem os builds daquela época.

## Staging e progresso

A Etapa 02.1 reproduziu um pedido ainda pendente aos 600 s simulados. O pool conhecia o tamanho da próxima alocação, mas ignorava quem já tinha esperado. Além disso, um slot adiado podia encerrar todo o passe de descritores.

- Em `pool.rs`, cada primeiro adiamento de um prefetch elegível registra o endereço do recurso, a geração da cópia host e o tamanho. A ordem de entrada representa a idade. Depois de processar os vencimentos da quarentena, o pool procura o pedido mais antigo que cabe em **uma faixa contígua**. Diante de um solicitante mais novo, desconta temporariamente essa faixa enquanto procura espaço para ele. A reserva só existe sob o mutex do pool. Retornar a faixa à estrutura de intervalos não publica nem libera um recurso GPU.
- Trabalho obrigatório tem precedência. Um pedido grande, sem faixa compatível, deixa pedidos menores progredirem. Reescrita de slot invalida a geração de escrita anterior na fila de descritores. Destruição do recurso cancela sua espera no pool. Uma nova geração ou mudança de tamanho substitui a reivindicação anterior. A ausência de tentativas por mais de 30 s expira a preferência na próxima consulta. O limite afeta apenas metadados de espera.
- A fila de descritores intercala slots adiados e trabalho ordinário. Entre adiados, prefere o que há mais frames não recebe tentativa. O slot pode voltar no frame seguinte. Um adiamento local permite tentar o próximo slot dentro do orçamento do passe. O backoff global por OOM continua interrompendo trabalho especulativo.
- No teste adversarial corrigido, durante **240 ciclos**, dois pedidos novos tentaram entrar antes do antigo a cada vencimento. Um novo usou a metade livre, o outro foi adiado e o antigo recebeu a metade reservada. A espera do antigo foi **2,5 s simulados** em cada ciclo, inclusive P50, P95 e P99. O controle do teste anterior ainda reproduz 241 recusas e 600 s de espera. Na rajada de 32 pedidos simultâneos o limite de um bloco de 64 MiB ainda admite apenas dois pedidos de 32 MiB por janela. Os P50/P95/P99 adaptativos são 17,5/37,5/37,5 s. A convencional admite a rajada aos 0 s, usando 16 blocos.
- A garantia demonstrada depende de novas tentativas elegíveis e de capacidade compatível recorrente depois do trabalho obrigatório. Fragmentação, cancelamento, falta de budget ou ausência de espaço seguro podem prolongar a espera. A busca sob o mutex examina pendências e intervalos livres. Seu custo com dezenas de milhares de slots continua a exigir perfil em cena. O prazo da quarentena continua em 2.500 ms.

## Scratch e pressão variável

O estoque anterior exigia tamanho idêntico e rejeitava devoluções quando atingia o teto em bytes. Depois de uma fase normal, chunks grandes podiam ocupar o espaço necessário para guardar os pequenos usados na fase crítica. Na Etapa 02.1 esse padrão produziu 40.862 tentativas em 2.400 rodadas adaptativas, contra 4.862 convencionais. Uma versão intermediária que preferia reter os pequenos já reduziu a contagem para 4.814, mas o primeiro par ainda levou 56,60 s na adaptativa contra 49,11 s na convencional.

No código final, a retirada tenta a classe preferida primeiro. No modo adaptativo, caso ela esteja vazia, pode usar o menor chunk ocioso que comporte o pedido alinhado. Em pressão normal o tamanho preferido limita a capacidade emprestada. Em pressão alta o teto é duas vezes a classe solicitada. O alocador contabiliza a capacidade real recebida. Ao devolver um chunk pequeno com o estoque cheio, pode descartar um maior já ocioso. A destruição ocorre fora do lock. Uploads que exigem um tamanho específico continuam solicitando correspondência exata. O teto total do estoque e as bandas de histerese da pressão continuam aplicáveis. A política evita reservar uma cota fixa para cada classe.

Cada `HostList` possui os chunks enquanto grava e durante seu uso pela GPU. As listas do ensaio só devolvem os chunks após a fence. O benchmark conserva o alinhamento de 256 bytes e verifica os dados no destino. O ensaio de tamanhos mistos alterna 160, 320, 640 e 1.280 KiB, copia os primeiros 160 KiB de cada slice e executa o trim real do estoque em um ponto predeterminado de cada ciclo. A pressão e o instante do trim são injetados. A amostragem periódica do sistema em uma aplicação continua dependente de RAM, commit e budgets DXGI reais.

A telemetria diferencia tentativas de obter chunks novos, pedidos falhos após recuperação, chunks criados, retiradas do estoque e destruições do último dono do chunk. Também conta as tentativas reais de upload, suas falhas e os uploads prontos após mapeamento. Uma nova tentativa após OOM conta novamente neste último grupo. Destruir o dono do chunk pode deixar referências COM externas ativas. Esses contadores não medem diretamente memória física devolvida ao Windows.

## OOM, tradução e integridade

A recuperação de uma transferência tenta novamente no máximo uma vez, após OOM e liberação de snapshots ociosos. Uma falha obrigatória preserva o primeiro HRESULT na gravação também no modo convencional. O caminho compartilhado de uploads obrigatórios preserva o erro do driver. O `Close` da lista traduzida consulta todas as partes. A fila verifica o lote antes de destacá-las, inclusive quando uma espera o dividiria em múltiplas submissões. A guarda no envio ao host continua como segunda verificação. Um Close de frontend thin pode retornar antes da tradução. Se o erro chegar à submissão, o runtime aciona o caminho fatal com o HRESULT antes de executar a lista incompleta.

O teste usa processos filhos com `VICTORY_THIN=1`, fila assíncrona, listas divididas por espera e alocação convencional. Injeta a falha em uma operação traduzida em outra thread. Verifica retry bem-sucedido, falha persistente na segunda parte, HRESULT `0x8007000e`, Reset de uma gravação descartada e nova submissão válida. Um quarto caso segura o tradutor até o frontend já ter enfileirado a submissão. O callback de falha confirma a thread `victory-submit` e **zero submissões D3D12 iniciadas**, inclusive da parte anterior válida. A injeção controlada evita esgotar a memória do Windows. O erro nativo de `ID3D12GraphicsCommandList::Close` causado pelo próprio driver e a remoção de dispositivo conservam seus caminhos de diagnóstico existentes.

## Método de medição

RTX 3050 Laptop de 6 GB, D3D12, driver 621.40. Processos novos com `VICTORY_ADAPTER=RTX`, alternando a ordem convencional/adaptativa entre pares. As cargas são próprias. O ensaio fixo usa 24 pares de 36 rodadas. Os ensaios variável e misto usam três pares de 2.400 e 720 rodadas, respectivamente. São 32 listas e 10 MiB transferidos em cada rodada. Os percentis usam posto mais próximo, excluindo as seis primeiras rodadas por processo. Picos de memória e contadores incluem o aquecimento. O teste gráfico independente usa dois draws com limites de profundidade em alvo RGBA 4 × 4 e verifica via readback o componente esperado do pixel (0 ou 255). A determinística do staging usa relógio simulado.

## Resultados finais no hardware local

| Carga | Política | Rodada P50 / P95 / P99 (ms) | Duração mediana por processo (s) | Pico scratch (MiB) | Pico privado (MiB) | Pico working set (MiB) | Pico DXGI compartilhado (MiB) |
|---|---|---:|---:|---:|---:|---:|---:|
| Alta fixa | Convencional | 6,03 / 7,74 / 9,46 | 0,62 | 136,0 | 295,8 | 264,8 | 179,2 |
| Alta fixa | Adaptativa | 5,42 / 7,41 / 8,15 | 0,59 | 16,0 | 175,6 | 144,8 | 59,2 |
| Variável | Convencional | 14,28 / 20,85 / 25,17 | 56,73 | 136,0 | 295,4 | 265,3 | 179,2 |
| Variável | Adaptativa | 15,09 / 24,77 / 26,05 | 64,50 | 136,0 | 295,1 | 264,8 | 179,2 |
| Mista com trim | Convencional | 14,33 / 24,44 / 27,08 | 17,82 | 132,0 | 300,9 | 269,7 | 175,2 |
| Mista com trim | Adaptativa | 14,44 / 24,57 / 26,68 | 17,02 | 132,0 | 312,8 | 282,1 | 195,2 |

Os picos abrangem todos os processos da configuração. O pico de scratch da carga variável inclui as fases normais. O componente DXGI local ficou em 11,4 MiB no ensaio fixo.

| Carga | Política | Tentativas de upload no driver | Pedidos de chunk novo | Pedidos falhos | Chunks criados | Reúsos | Chunks destruídos |
|---|---|---:|---:|---:|---:|---:|---:|
| Alta fixa | Convencional | 134 | 134 | 0 | 134 | 2.170 | 72 |
| Alta fixa | Adaptativa | 64 | 64 | 0 | 64 | 2.240 | 0 |
| Variável | Convencional | 4.862 | 4.862 | 0 | 4.862 | 148.738 | 4.800 |
| Variável | Adaptativa | 135 | 135 | 0 | 135 | 153.465 | 43 |
| Mista com trim | Convencional | 1.049 | 1.049 | 0 | 1.049 | 27.751 | 1.002 |
| Mista com trim | Adaptativa | 503 | 503 | 0 | 503 | 39.177 | 439 |

Contagens medianas por processo. A amostra final ocorre depois da destruição das listas e antes do encerramento do processo, quando ainda pode haver chunks ociosos no estoque.

Em pressão alta fixa, a diferença de P99 adaptativa menos convencional foi -1,31 ms. O intervalo percentil de 95% por bootstrap de 4.000 reamostragens dos pares de processos, semente 22, foi de -2,12 a 0,05 ms.

Na carga variável, a adaptativa passou de 40.862 criações na Etapa 02.1 para 135 na mediana final. A redução foi de 99,7%. A convencional anterior teve 4.862 criações. Os private bytes máximos anteriores foram 294,6 e 294,8 MiB, respectivamente nas políticas convencional e adaptativa. As medidas históricas não formam pares com as novas.

| Carga | Par | Duração convencional / adaptativa (s) | P99 convencional / adaptativo (ms) |
|---|---:|---:|---:|
| Variável | 1 | 56,73 / 57,79 | 24,98 / 26,05 |
| Variável | 2 | 62,25 / 68,31 | 27,26 / 26,17 |
| Variável | 3 | 52,94 / 64,50 | 22,42 / 26,00 |
| Mista com trim | 1 | 18,17 / 16,78 | 26,85 / 26,73 |
| Mista com trim | 2 | 16,78 / 17,56 | 26,61 / 25,65 |
| Mista com trim | 3 | 17,82 / 17,02 | 27,19 / 26,97 |

## Interpretação e critérios de aceitação

**O critério de ausência de regressão relevante e reproduzível sob pressão variável ficou aberto.** A duração aumentou nos três pares e a mediana subiu 13,7%. O P95 agregado subiu 18,8%. O P99 aumentou em dois pares e caiu em um. As esperas de fence P50/P95/P99 foram 8,47/12,55/16,59 ms na convencional e 8,71/16,78/17,54 ms na adaptativa. A submissão P50 subiu de 86 para 131 µs. A redução de criações resolve o problema de alocação medido na Etapa 02.1, mas explica apenas parte do custo da rodada. A medição inclui preparação de 32 listas, escrita CPU, cópia e sincronização. Atribuir a diferença restante ao estoque, ao driver ou ao escalonamento exige medição por fase, com clocks e temperatura registrados por execução.

A carga mista com recuperação periódica reduziu as criações de 1.049 para 503 e teve P99 menor nos três pares. O pico privado da adaptativa ficou 11,9 MiB maior e o pico compartilhado ficou 20 MiB maior. Isso indica que tamanhos compatíveis e memória mantida por listas diferentes precisam continuar sendo medidos em conjunto. Em pressão alta constante o ganho de scratch foi de 88,2%, com 120 MiB a menos no pico DXGI compartilhado. Mantém-se a escolha aprovada de ativação experimental explícita.

Foram verificadas 48 cópias finais de 10 MiB na carga fixa, 720 conferências completas de 10 MiB na variável e 216 na mista, após as respectivas fences. No caso misto, as verificações cobrem a região efetivamente escrita e copiada de cada alocação. Os seis processos do teste gráfico independente passaram na comparação do componente de pixel esperado. O teste adicional com a fila bloqueada verificou 320 KiB em dois chunks. FPS em cena, efeitos visuais do adiamento de texturas, pressão de memória natural, sessões de horas e outras configurações de RAM/VRAM continuam pendentes.

## Validação e reprodução

| Comando | Resultado |
|---|---|
| `cargo check --workspace` | Concluído |
| `cargo test -p victory-gpu --lib` | 473 aprovados, 39 ignorados |
| `cargo test -p victory-gpu --lib --features diagnostics` | 526 aprovados, 39 ignorados |
| `cargo test --workspace` | 1.145 aprovados, 52 ignorados, cada teste contado uma vez |
| `cargo clippy -p victory-gpu --all-targets` | Concluído com o aviso preexistente de `manual_is_multiple_of` em `shadow.rs` |
| `cargo xtask policy` | 303 arquivos aprovados |
| `cargo build --release -p victory` | Concluído, executável em `target/release/victory.exe`; aviso informativo preexistente do linker MSVC |

As suítes usaram uma thread de teste por processo, conforme a baseline serial. Os três casos de configuração rodaram em processos independentes. Os ensaios de OOM encerraram somente os filhos destinados à injeção fatal. Os benchmarks ignorados pela suíte comum rodaram explicitamente. Os logs finais estão em `target/etapa022-final-*.log`. Para reproduzir, definir o adaptador e o modo antes de cada processo, alternar a ordem por par e trocar o filtro entre `scratch_allocation_comparison`, `scratch_pressure_cycles` e `scratch_mixed_recovery`.

```powershell
$env:VICTORY_ADAPTER = 'RTX'
$env:VICTORY_ADAPTIVE_MEMORY = '1'
cargo test --offline -p victory-gpu --lib scratch_pressure_cycles -- --ignored --nocapture --test-threads=1
```

## Validação A/B final controlada (29/11/2026) e encerramento da Etapa 02

Executada na RTX 3050 Laptop de 6 GB (driver `621.40`, Windows 11, 16 GB RAM), sobre `main` @ `90bfc49ee7faeca728b00063911767bdaffd581a`, binário release `target/release/victory.exe` (`11.555.328 bytes`, SHA-256 `F268216D05A003C7362BA9574DB654EA0CF58CE2093382C343738ED7BFE2E841`). Pré-condições atendidas (`7.904,7 MiB` RAM livre, `12.704,7 MiB` commit livre, `0 MiB` VRAM, GPU `0%` a `43,9°C`), com kill-switch ativo (`< 768 MiB` RAM por 3 s ou `< 1.536 MiB` commit; **0 disparos**).

| Carga (pares alternados) | Política | Duração média (s) | Rodada P50 / P95 / P99 (ms) | Pico scratch (MiB) | Pico privado (MiB) | Pico DXGI compartilhado (MiB) | Criações / Reúsos / Destruídos |
|---|---|---:|---:|---:|---:|---:|---:|
| Alta fixa (6 pares) | Convencional (`=0`) | 1,01 | 6,33 / 7,99 / 10,98 | 136,0 | 295,7 | 179,2 | 134 / 2.170 / 72 |
| Alta fixa (6 pares) | Adaptativa (`=1`) | 0,72 | 5,71 / 8,22 / 9,06 | 16,0 | 175,6 | 59,2 | 64 / 2.240 / 0 |
| Variável (2 pares × 2.400) | Convencional (`=0`) | 81,14 | 23,20 / 29,11 / 31,16 | 136,0 | 295,1 | 179,2 | 4.862 / 148.738 / 4.800 |
| Variável (2 pares × 2.400) | Adaptativa (`=1`) | 71,05 | 15,67 / 26,48 / 28,74 | 136,0 | 295,8 | 179,2 | 135 / 153.465 / 43 |
| Mista c/ trim (2 pares × 720) | Convencional (`=0`) | 19,04 | 15,21 / 27,82 / 32,14 | 132,0 | 296,5 | 175,2 | 1.049 / 27.751 / 1.002 |
| Mista c/ trim (2 pares × 720) | Adaptativa (`=1`) | 16,56 | 14,19 / 22,96 / 27,24 | 132,0 | 313,1 | 195,2 | 503 / 39.177 / 439 |

- **Integridade e contratos:** 24/24 verificações aprovadas (`depth_bounds` pixel readback, `reserved_texture_is_tiled_even_with_texture_pool_on`, `buffer_data_reaches_the_host_texture`, OOM recovery/abort e 5 testes determinísticos de staging/quarentena em ambos os modos).
- **Observação de clocks:** Os logs de GPU registraram transições de P-state (`442–457 MHz / 810 MHz` vs `1432 MHz / 5411 MHz`), explicando a variância de `wait_us` entre sessões em `cycles`.
- **Decisão aprovada:** Encerrar a Etapa 02 no escopo experimental mantendo **`VICTORY_ADAPTIVE_MEMORY` desativada por padrão (`0`, opt-in)**.
- **Limitações e validações práticas pendentes:** (1) par A/B controlado em cena real do título comparando `VICTORY_ADAPTIVE_MEMORY=0` vs `1` sob pressão natural de 16 GB RAM / 6 GB VRAM (FPS reais, `shared VRAM`, `staging resting`, `staging_postponed` e integridade visual); (2) ajuste do aumento de pico de memória na carga mista com trim (`+16,6 MiB` private / `+20,0 MiB` shared VRAM); (3) validação de estabilidade em sessões prolongadas.
