# Etapa 07 — Pipeline gráfico, shaders e card buffers

## Referência e método

O desenvolvimento partiu de `e1c3c86e821938d9ae1f9fa4b3be7cbe9c70a85a` na `main`. A implementação 06.2 está em `366af46`, o relatório em `ff315ba`, e os dois commits seguintes corrigem o CI. Antes dos builds, o executável 06.2 foi copiado para `target/stage07-baseline/victory.exe`. Seu SHA-256, `7BC90FA96430B3BFCA95A655DE1CB0D83AF214922D6F3E843D995B57D369E846`, coincide com o publicado na Etapa 06.2. O binário de testes release daquela etapa também foi preservado, com SHA-256 `4F5729C0A42B25F8716FB65EEE355D044E854E23731B530E35E8C29514F3AE17`.

O log interativo de 1 de dezembro, `victory-nvidia-play-20261201-224721-14580.log`, tem 26.756 linhas e SHA-256 `527F4C4BD022CF8B844C86E985D16C38973842BADF061A8665D06DE9CF6D1DAA`. O cabeçalho identifica Series S e DLSS Performance. Streamline confirma 960 × 540 → 1920 × 1080, sem Frame Generation. A telemetria identifica escalonamento convencional com oito workers THIN e residência experimental desligada. O perfil usou alocação convencional. O log antecede a identificação por hash no cabeçalho.

O parser percorreu o arquivo inteiro. As 321 janelas de frame somam 5.864 frames. Para a análise 3D, o critério das etapas anteriores seleciona as 51 linhas de FPS com pelo menos 1.000 draws/frame. A média aritmética dos FPS dessas janelas é 9,81, intervalo de 2,7 a 13,4. O maior frame da sessão durou 2.947,5 ms. Nas janelas 3D, o frame médio da janela mediana durou 94,5 ms, quase três orçamentos de 33,3 ms. As medianas dos P50/P95/P99 das janelas mais próximas foram 88,7/128,8/138,2 ms. A distribuição completa das durações individuais seria necessária para obter percentis globais exatos.

## Caminho do frame e ranking antes das mudanças

| Prioridade | Caminho e observação | Interpretação |
|---|---|---|
| 1 | THIN traduz comandos em listas D3D12. `queue/behind` agrupa submissões e `host` prepara passos, mirrors, uploads e preludes. Mediana de 42,3 ms ativos/frame na preparação, até 128,3 ms. Cerca de 38.790 chamadas THIN/frame na janela mediana. | A preparação serial por si só excedeu 33,3 ms. O pareamento pelo timestamp mais próximo, diferença máxima de 9,8 ms, deu 401,6 ms/frame de THIN somados entre workers. A estimativa preliminar de 396 ms depende da seleção. Esses tempos se sobrepõem. |
| 2 | O relógio de fila estimou 92% de ocupação mediana. Foram 4.134 draws/frame na mediana e até 8.508. As listas incluem dispatches, clamps, ExecuteIndirect, transições de RT/depth, cópias, composição e apresentação. | A fila permaneceu ocupada durante boa parte das janelas. O relógio inclui latências de submissão e notificação da fence. O log carece de contadores de unidades de shader, cache, tráfego DRAM e faltas de página. A classificação entre computação, largura de banda e espera por dados continua aberta. |
| 3 | 65 janelas de residência somaram 172.170 pedidos. O contador cumulativo chegou a 145,70 s em MakeResident. Só a categoria card somou 140.697 pedidos e 5.830.338.884 bytes solicitados, média de 40,5 KiB/pedido. | Card responde por 81,7% das solicitações. A categoria reúne UAV default, GPU_UPLOAD e usos internos diferentes. O histórico não separa o número de budgets, hashes, mirrors, temporários e argumentos indiretos. |
| 4 | RAM livre chegou a 143 MiB, commit livre a 480 MiB, private bytes a 19.488 MiB, working set a 12.005 MiB e DXGI não local a 7.250 MiB. Staging chegou a 1.856 MiB de backing e 1.795 MiB em quarentena. Houve 57 notificações de falta de espaço. | A pressão compromete a interpretação das últimas cargas. Não há medida de I/O real de paginação. Working set, commit, backing e uso não local têm sobreposição. |
| 5 | Shader containers entram por hash, tradução lazy por `OnceLock`, cache em disco por versão/configuração/host. Workers em `pipeline/make.rs` preparam PSOs. A última gravação da biblioteca informou 1.300 criações e 1.065 cargas. | O código admitia dois misses para o mesmo nome antes do primeiro StorePipeline. A frequência real desse caso só poderá ser observada com o contador novo. |

Outras categorias de residência somaram 16.797 solicitações shared, 13.710 de upload, 944 de texturas committed e 22 de heaps de textura. O uso local máximo foi 4.613 MiB. A normalização de toda a sessão dá aproximadamente 29,4 pedidos de residência/frame, 24,0 card/frame e 24,8 ms acumulados de chamadas de residência/frame. As janelas de telemetria e de apresentação têm bordas diferentes. Chamadas em threads distintas podem se sobrepor.

| Trecho do frame | Código e dependência observável |
|---|---|
| Comandos e shaders | Os workers THIN gravam listas. `pipeline::shader` compartilha containers e mantém a tradução lazy. `pipeline/make.rs` agenda a preparação dos PSOs. Um PSO necessário no primeiro uso cria uma dependência entre preparação e gravação. |
| Estado gráfico | `draw::State::bind` escolhe o pipeline e os heaps, reconstrói tabelas e root views conforme o estado. Formatos de RT/depth e root signature participam da criação da PSO em `pipeline/host.rs`. |
| Execução | Draws e dispatches diretos gravam na lista atual. No caminho indireto, o clamp computa os argumentos visíveis à GPU antes de ExecuteIndirect. As transições protegem leitura/escrita de argumentos, contadores, render targets e cópias. |
| Dados e submissão | As listas conservam as referências a descritores, uploads e staging. O host prepara intervalos modificados, submete preludes e listas e agenda readbacks. O consumidor só pode ler o resultado depois da fence da cópia. |
| Apresentação | `queue/behind.rs` encaminha a apresentação, `Host::present_planes` compõe as superfícies e `streamline.rs` integra o upscaler e o swap chain. Medir o intervalo entre apresentações inclui atrasos anteriores do produtor. |

No caminho dos draws, `draw.rs` já compara heaps, root signatures e PSO pelo objeto host, prepara tabelas dinâmicas e trata views/twins. Uma troca de heap pode invalidar bindings. `indirect/batch.rs` já agrupa clamps, com barreiras e orçamento próprios. A auditoria não demonstrou equivalência para descartar mais draws, fundir dispatches arbitrários ou manter root constants através de um ExecuteIndirect que os modifique. O log já registra draws sem pipeline e passes omitidos pelo perfil histórico, inclusive duas entradas em `VICTORY_LEAVE_OUT`. Essa limitação visual da baseline precisa fazer parte de qualquer comparação interativa.

Nos uploads, as medianas foram 18,0 MB enviados de memória própria por frame em 333 runs e 3,8 MB copiados de volta na linha global. Cada submissão mantém suas origens até a fence. Na preparação, 6.273 de 7.021 refreshes/frame nas respectivas medianas já eram reconhecidos como limpos. A etapa mantém detecção de escrita, materialização, readback e ordem das cópias. Aumento de pressão e tempo de driver podem ter várias causas. A única linha ERROR veio do Streamline, que informou não ter observado `presentCommon()`. O arquivo termina com suspensão da aplicação. A relação desse aviso com retenção ou FPS precisa de uma captura separada.

## Alterações e invariantes

| Opção, sempre opt-in | Implementação e alcance |
|---|---|
| `VICTORY_CARD_BUDGET_POOL=1` | Reúso exclusivo do UAV de 256 bytes usado pelo contador de ExecuteIndirect. Somente listas executadas e devolvidas por `list::recycle` podem cedê-lo. O fechamento anterior volta a COMMON. A lista seguinte zera os cinco dwords utilizados antes do primeiro clamp. Nenhum endereço é compartilhado por listas vivas. O pool guarda até 32 recursos, expira entradas após 2 s no próximo sweep e libera sob pressão. Suspende retenção a partir de 85% do orçamento local e retoma abaixo de 75%, com a proteção de RAM. Listas e outros recursos em voo conservam suas referências. |
| `VICTORY_CARD_CREATE_RESIDENT=1` | Para UAVs committed em heap DEFAULT, CreateCommittedResource cria backing inicialmente residente e preserva o flush de mapeamento da camada antes de retornar. O custo de residência passa para a criação. GPU_UPLOAD, heaps de textura e readbacks seguem seus caminhos próprios. |
| `VICTORY_PSO_COALESCE=1` | Serializa solicitações simultâneas do mesmo nome até o fim de load/create/store. Nomes distintos compilam em paralelo. Cada chamada continua oferecendo seu descritor tipado à biblioteca D3D12, com root signature, bytecode, formatos e estado. Uma recusa permite nova compilação. A guarda libera waiters também em unwind. O caminho de static samplers mantém a exceção existente. |

O patch comum corrige a interpretação de `u64::MAX` na fence do relay e verifica conclusão em mapeamento, submissão síncrona, settle e readback. Um sinal ou uma espera que falha não permite publicar conclusão e retornar um budget. A barreira de transição de cada recurso e a proteção por lag da Etapa 06.1 permanecem no caminho. A criação com residência implícita segue o contrato D3D12. [Microsoft Learn, CreateCommittedResource](https://learn.microsoft.com/en-us/windows/win32/api/d3d12/nf-d3d12-id3d12device-createcommittedresource).

O pool usa recursos inteiros. Cada um tem estado próprio durante COPY_DEST, UAV e COPY_SOURCE. Subalocar budgets num único buffer exigiria compatibilizar essas transições entre listas simultâneas. A mesma razão impede generalizar os resultados para mirrors ou recursos visíveis ao aplicativo. A hipótese de traduções repetidas do mesmo shader dentro de um mesmo objeto já é coberta por interning e `OnceLock`. O teste concorrente verifica identidade compartilhada para bytes iguais e separação para bytes diferentes.

## Telemetria e reprodução

`graphics pipeline telemetry (5s)` informa as três opções, políticas de residência/memória e número do frame. Draws/dispatches, hits/misses de shader em disco, PSOs criados/carregados, esperas por nome e wrappers de PSO liberados são cumulativos. Liberar um wrapper não determina a hora em que o driver recupera memória. Os campos de budget informam criações, retiradas do pool e bytes estimados de backing vinculados às listas ou disponíveis no pool. A estimativa usa GetResourceAllocationInfo. Um try-lock ocupado produz `None`. UAVs criados com residência implícita são contados após o flush. Os contadores de MakeResident por origem continuam em deltas de cinco segundos. O cabeçalho de `play` registra o BLAKE3 dos bytes do executável e a revisão-base quando fornecida no build. A revisão sozinha não identifica o candidato sem commit.

Para frame times reais, usar as janelas de apresentação já existentes. As linhas de preparação, lock/fence, bytes de upload/readback e refreshes evitados vêm das Etapas 04–06.2. O diagnóstico `VICTORY_CARD_SPANS=1` mede submissões com timestamp queries que aguardam a fence antes de reutilizar slots. `VICTORY_GPU_TIMING` mede categorias por comando no build de diagnóstico e pode alterar o paralelismo. Nenhuma dessas fontes reconstrói retroativamente os tempos de shader de uma sessão sem captura.

Os comparativos usam processos de teste Rust release com cenas e shaders do projeto. O executável CLI foi preservado para o A/B interativo posterior. Na matriz, A usa código da baseline, B usa o candidato convencional, C liga as três opções acima, D acrescenta residência e E acrescenta residência e alocação adaptativa. Os perfis individuais do script são `pool`, `creation` e `pso`. Todos os processos recebem `VICTORY_ADAPTER=RTX`, `VICTORY_BUFFERS_AHEAD=0`, `VICTORY_WAIT_RESIDENT=1`, `VICTORY_BUDGET_PACK=1` e `VICTORY_INDIRECT_CARD_BUDGET=1`. Os bins de teste de A foram recompilados com os respectivos fixtures, sem trocar a implementação da baseline. O fixture de budgets cria quatro listas novas por rodada para medir redistribuição entre listas. Ele representa churn, enquanto a aplicação também pode reutilizar uma lista inteira, com o budget que já reteve.

O snapshot dos fontes da baseline para o ensaio de PSOs foi extraído com `git archive HEAD`. A única adição nesse snapshot foi o teste `stage07_pso_benchmark`. O binário desse ensaio tem SHA-256 `C8239039E15062145C7701A7C1717FFDFC782206DD6B928D6818C10C69D46780`. O outro binário de teste de A, usado para budgets e fixtures anteriores, tem SHA-256 `0BBEEA0B13DCCA48C0FB3C0B75A9C253A6FDB9362C1DA11154A3B880783067EC`. Foi construído antes das alterações de produção, com o fixture de budgets e um construtor de teste para listas concluídas.

O script `scripts/bench-stage07.py` aceita binário de testes, nome de teste, perfil e rótulo. Para benchmarks ignorados na suíte padrão, acrescentar `--ignored`. Exemplo em PowerShell a partir da raiz:

```powershell
$testExe = (Get-ChildItem target/release/deps/victory_gpu-*.exe | Sort-Object LastWriteTime -Descending | Select-Object -First 1).FullName
python scripts/bench-stage07.py $testExe stage07_budget_benchmark C budget-C --ignored
```

A sentinela requer duas leituras de GPU em repouso, pelo menos 4 GiB de RAM e 6 GiB de commit disponíveis. Amostra RAM/commit e orçamento não local por processo aproximadamente a cada 25 ms. O limite é 768 MiB de RAM por 3 s, 1.536 MiB de commit, 90% do orçamento não local, OOM, device removal ou 10 s sem conclusão do fixture curto. Os picos entre amostras podem escapar. O staging injeta pressão no alocador com relógio simulado e verifica as cópias em D3D12. Os outros testes não induzem exaustão física no computador.

A tentativa de capturar o perfil GPU com uma sessão dedicada do WPR retornou `0xc5585011` ao habilitar a permissão de profiling. A comparação de draws usa as consultas de timestamp D3D12 embutidas no fixture. O erro do WPR e os resultados brutos ficam em `target/stage07-results`. A revisão não alterou permissões de profiling do Windows.

## Validação automatizada e build

| Comando | Resultado final |
|---|---|
| `cargo check --workspace` | Concluído |
| `cargo test -p victory-gpu --lib -- --test-threads=1` | 524 aprovados, 48 ignorados |
| `cargo test -p victory-gpu --lib --features diagnostics -- --test-threads=1` | 577 aprovados, 48 ignorados |
| `cargo test --workspace -- --test-threads=1` | 1.196 aprovados, 61 ignorados, zero falhas. Contagem por suíte principal, sem duplicar subprocessos de teste. |
| `cargo clippy -p victory-gpu --all-targets` | Concluído sem warnings |
| `cargo xtask policy` | 318 arquivos verificados |
| `cargo build --release -p victory` | Concluído. O linker MSVC emitiu a mensagem de criação de `.lib` e `.exp`, classificada pelo rustc como warning. O workspace também apresentou essa mensagem. |

Na primeira execução, um teste antigo do relay esperava que `GetCompletedValue() == u64::MAX` liberasse todos os voos. O teste foi corrigido para cobrir tanto o maior valor de conclusão utilizável quanto a sentinela de device removal. As suítes acima foram repetidas com a correção. Os benchmarks selecionados que a suíte ignora por padrão foram chamados individualmente na matriz. Os dois comandos de lint do CI também passaram localmente, com `--workspace --all-targets --locked -- -D warnings` e sua variante `--all-features`.

O release em `target/release/victory.exe` tem 11.740.160 bytes e SHA-256 `9764EBB29B2B26151958D4F7B7877580DF717BD073B897458D421674F9CD7138`. O comando `victory.exe --version` retornou `victory 0.1.0`. O executável release de testes do candidato tem SHA-256 `CF616D22A2F84DCEF40153AD22CC3DED43A2E37620F2177B6E6E55DF0F7CCE3A`.

## Impacto individual e combinado

Cada célula com dois valores apresenta as passagens de ida e volta do mesmo perfil. Na carga de budgets, cada passagem mede 64 rodadas depois de quatro de aquecimento. Cada rodada grava, executa e lê o resultado de quatro listas. Uma chamada explícita de residência de outra alocação permanece em todos os perfis otimizados. No ensaio de PSOs, cada passagem mede 32 chaves frias depois de quatro de aquecimento, com quatro solicitações concorrentes por chave.

| Perfil | Criações de card / chamadas explícitas de residência por passagem | P50 da rodada de buffers (µs) | P95 da rodada de buffers (µs) | P99 da rodada de buffers (µs) | PSOs criados por 128 solicitações | P50 da rodada de PSOs (µs) |
|---|---|---|---|---|---|---|
| A · 06.2 | 256 / 257 | 1.979 · 1.942 | 2.187 · 2.138 | 2.287 · 2.333 | 105 · 98 | 335 · 288 |
| B · 07 convencional | 256 / 257 | 2.015 · 2.101 | 2.310 · 2.469 | 2.375 · 3.174 | 99 · 97 | 298 · 281 |
| Apenas pool | 0 / 1 | 1.191 · 1.145 | 1.515 · 1.404 | 1.671 · 1.560 | — | — |
| Apenas criação residente | 256 / 1 | 2.016 · 1.952 | 2.241 · 2.341 | 2.430 · 3.430 | — | — |
| Apenas coordenação de PSOs | — | — | — | — | 32 · 32 | 275 · 299 |
| C · três opções | 0 / 1 | 1.161 · 1.129 | 1.429 · 1.499 | 1.607 · 1.714 | 32 · 32 | 264 · 280 |
| D · C + residência | 0 / 1 | 1.138 · 1.196 | 1.409 · 1.387 | 3.254 · 1.584 | 32 · 32 | 269 · 276 |
| E · D + adaptativa | 0 / 1 | 1.142 · 1.181 | 1.369 · 1.379 | 1.461 · 1.640 | 32 · 32 | 273 · 283 |

O pool isolado reduziu a mediana da rodada em 41% e 46% frente a B. Reúso após o aquecimento explica a economia de 256 criações. Criar residente isoladamente preservou as 256 criações e retirou 256 chamadas explícitas. O efeito no tempo da rodada foi pequeno e o P99 subiu nas duas réplicas frente a B. Isso indica que contar chamadas evitadas é insuficiente para decidir sobre a opção. No perfil convencional B, o P95/P99 da rodada de budgets foi maior nas duas passagens do que em A. No perfil D o P99 chegou a 3.254 µs em uma passagem. A segurança de fences e a telemetria comum integram B, e o desenho não isola seu custo individual.

A coordenação de PSOs reduziu criações de 99 e 97 em B para 32 em cada passagem, cerca de 67%. A biblioteca atendeu as outras 96 solicitações por passagem. A latência da coordenação isolada variou de sinal entre as réplicas. O experimento demonstra concorrência para a mesma chave na carga autoral. A frequência desse padrão na cutscene ainda precisa ser medida.

## Execução GPU, streaming e integridade

O ensaio de draws grava 3.200 draws indiretos por frame. A tabela usa o mesmo caminho de orçamento local em grupos de 32, mediana de nove frames por processo. O ensaio de dispatch usa o primeiro adaptador físico enumerado por DXGI e 2.355 dispatches com um clamp a cada 48. Seu cronômetro mede a melhor de seis submissões até a conclusão. Só a coluna de draws GPU usa timestamps no dispositivo.

| Perfil | Draws GPU (ms) | Gravação CPU dos draws (ms) | Dispatches até conclusão (ms) | Pico de backing em pressão fixa / variável / rajada (MiB) |
|---|---|---|---|---|
| A | 0,98 · 0,98 | 2,14 · 1,56 | 0,74 · 0,93 | 128 / 128 / 256 |
| B | 0,98 · 0,98 | 2,19 · 2,03 | 0,93 · 0,97 | 128 / 128 / 256 |
| C | 0,98 · 0,98 | 2,13 · 2,05 | 0,95 · 0,91 | 128 / 128 / 256 |
| D | 0,97 · 0,98 | 1,33 · 2,09 | 0,95 · 0,79 | 64 / 64 / 64 |
| E | 0,98 · 0,98 | 1,39 · 2,08 | 0,84 · 0,92 | 64 / 64 / 64 |

A diferença de até 0,01 ms nos timestamps não demonstra a meta de 20% na GPU. As variantes de barreiras que o fixture também compara já existiam na baseline e ficam fora da atribuição desta etapa. Os dispatches não mostraram aceleração consistente. A gravação CPU e a espera por submissão são métricas distintas.

O staging verificou 192 cópias sob pressão fixa, 192 sob pressão variável e 384 na rajada em cada perfil e passagem. A quarentena atingiu 120/120/240 MiB em A/B/C e zero em D/E. Os resultados reproduzem o caminho experimental da Etapa 06.2. O P95 da pressão variável foi 39 e 53 µs em B, 58 e 58 µs em C. As duas passagens mostram piora nessa métrica. Os logs incluem P50/P95/P99, chamadas adiadas e idade máxima da fila simulada.

Os cinco perfis passaram o teste de depth bounds. A baseline verificava a primeira amostra do render target. B–E verificaram os quatro canais RGBA de cada um dos 16 pixels em três saídas, incluindo depth bounds reaplicado após troca de lista e uma segunda passagem restrita por scissor. Os buffers tiveram verificação byte a byte após fence, com endereços GPU distintos para as quatro listas simultâneas, zeragem dos cinco dwords usados e leitura das quatro palavras de diagnóstico de cada lista. A suíte também cobre interning concorrente de shaders, identidade da chave de cache, especialização de estado e liberação de waiters após falha na criação.

Durante a primeira repetição de draws em A, o teste terminou com sucesso e liberou seu contexto GPU antes de o monitor observar a saída do processo. A sentinela recusou essa passagem pela ausência do orçamento DXGI. O monitor passou a reconhecer explicitamente a linha final de sucesso do libtest nessa fase de encerramento. Ele continua exigindo amostras durante o trabalho e uma saída de sucesso do processo. A passagem foi repetida e apenas a repetição válida entra na tabela.

## Preparação, submissão e tradução THIN

O teste de submissão usa 16 listas, 2.048 refreshes por rodada, duas modificações entre 128 buffers e 64 KiB de readback conferido por rodada. Foram 48 rodadas por processo, 40 cronometradas após o aquecimento. A coluna de submissão inclui a espera obrigatória pela GPU. A rodada completa inclui também a preparação. O ensaio separado de tradução usa oito workers, 40 frames, 16 listas com 4.000 chamadas por lista e quatro threads de carga concorrente. As séries de THIN foram A–B–C–C–B–A e B–D–E–E–D–B. Os números pertencem à opção convencional de oito workers dentro do fixture.

| Perfil | Submissão P50 (µs) | Submissão P95 (µs) | Submissão P99 (µs) | Rodada completa P50 (µs) | THIN P50 de parede (µs) |
|---|---|---|---|---|---|
| A | 202 · 204 | 255 · 281 | 329 · 289 | 309 · 311 | 135 · 129 |
| B | 209 · 201 | 250 · 224 | 270 · 253 | 319 · 308 | 122 · 128 e 104 · 93 |
| C | 199 · 211 | 235 · 272 | 290 · 598 | 305 · 324 | 124 · 117 |
| D | 202 · 204 | 249 · 246 | 268 · 254 | 309 · 318 | 116 · 121 |
| E | 198 · 201 | 240 · 261 | 272 · 340 | 303 · 307 | 89 · 106 |

As 48 leituras conferiram 3.145.728 bytes por processo. O P99 da submissão foi maior em C que em B nas duas passagens e chegou a 598 µs na volta. A meta de reduzir em 30% o custo de tradução e preparação segue em aberto. Houve variação substancial até entre as quatro passagens de B. As diferenças entre algoritmos antigos e novos que o fixture THIN imprime internamente pertencem à Etapa 05.

## Alcance, riscos e validação prática

Foram 83 execuções válidas com sentinela, em uma RTX 3050 Laptop de 6 GB, i5-13420H e Windows 11. Durante elas, os mínimos amostrados de RAM física e commit disponíveis foram 8.637 e 16.366 MiB. Os picos por processo de working set, private bytes, uso local e não local foram 331, 364, 20 e 221 MiB. Os quatro picos podem vir de instantes e processos diferentes. O cenário histórico chegou a apenas 143 MiB de RAM livre. Os testes reproduziram padrões de alocação e trabalho em voo com limites controlados. A estabilidade em sessões prolongadas sob a pressão do jogo e em outras combinações de RAM/VRAM permanece pendente.

Os achados mais sólidos são a eliminação de criações de budgets sob churn e a coordenação de builds duplicados de PSOs. A proporção dos 140.697 pedidos de card que realmente passa por esse pool é desconhecida no log histórico. Mirrors, scratch indireto, cópias de hash e outros UAVs têm lifetimes diferentes. O pool só atende o contador privado de 256 bytes, e a outra opção de criação residente afeta todos os UAVs committed criados por `Host::uav_buffer`. O risco desta última é deslocar a espera e a pressão para a criação. O custo de coordenação de PSOs também pode superar o trabalho evitado com cache quente.

A validação interativa precisa comparar a mesma sequência autorizada com resolução, DLSS, filtros, quantidade de workers, shader cache e aquecimento equivalentes. Comparar primeiro A, B e a opção isolada de pool, observando criações efetivamente evitadas, tempo de preparação, memória local/não local e P95/P99 de apresentação. A observação de CPU/GPU precisa de captura na mesma janela para separar execução de shaders, tráfego de memória e espera por dependências. O histórico de 9,81 FPS permanece a referência disponível. FPS interativo da Etapa 07, cumprimento de 33,3 ms/frame e estabilidade prolongada continuam sem medição.

Os dados por passagem estão em `target/stage07-results/comparativo.txt`. Os arquivos em `target/stage07-results/final` contêm saída dos testes, percentis, guardas e perfis. As mudanças de produção se concentram em `apps/victory/src/play.rs`, `crates/victory-gpu/src/host.rs`, `host/card_budgets.rs`, `list.rs`, `pipeline.rs`, `pipeline/host.rs` e `pipeline/library.rs`. A cobertura adicional está em `host/stage07_tests.rs`, nos módulos de pipeline e em `scripts/bench-stage07.py`.
