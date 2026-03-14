# WinVoice

WinVoice agora funciona como um utilitario residente em `Hybrid Tauri`: a janela principal serve apenas para configuracao, o app continua vivo na bandeja do sistema e a escuta pode ser alternada por atalho global. O fluxo operacional atual e `atalho -> hotword -> comando -> preview seguro -> confirmacao -> execucao -> TTS`, sem agente DOM generico em sites de terceiros.

## Estado Atual

- Backend Rust/Tauri como autoridade para decidir e executar acoes web
- UI desktop em `ui/` focada apenas em configuracao e diagnostico
- Janela overlay no canto inferior direito mostrando o plano de execucao ate a conclusao
- Atalho global padrao `Ctrl + Win + I` para ligar ou desligar a escuta em background
- Bandeja do sistema com menu para abrir a configuracao, ativar escuta, desativar escuta e sair
- Pipeline de voz com:
  - hotword `computador`
  - STT local via `Vosk` ou `Whisper`
  - confirmacao por voz com gramaticas restritas
  - TTS sincronizado no Windows
- Automacao web limitada a tres intencoes:
  - `abrir_site`
  - `pesquisar_web`
  - `abrir_url_allowlisted`
- URLs com esquema inseguro ou dominio fora da allowlist sao recusadas
- O prototipo Python original continua no repositorio como referencia de legado

## Estrutura

- [`src-tauri/`](C:/Users/clebs/Desktop/Rust/WinVoice/src-tauri) contem o backend Tauri/Rust
- [`src-tauri/src/browser.rs`](C:/Users/clebs/Desktop/Rust/WinVoice/src-tauri/src/browser.rs) implementa parser, policy e execucao das acoes web
- [`src-tauri/src/voice.rs`](C:/Users/clebs/Desktop/Rust/WinVoice/src-tauri/src/voice.rs) implementa hotword, STT, coordenacao de sessao e TTS
- [`ui/`](C:/Users/clebs/Desktop/Rust/WinVoice/ui) contem a janela de configuracao e o overlay de execucao
- [`src-tauri/src/runtime.rs`](C:/Users/clebs/Desktop/Rust/WinVoice/src-tauri/src/runtime.rs) centraliza runtime residente, tray, atalho global, configuracao persistida e diagnosticos
- [`src-tauri/src/settings.rs`](C:/Users/clebs/Desktop/Rust/WinVoice/src-tauri/src/settings.rs) persiste o estado da app com `tauri-plugin-store`
- [`src-tauri/src/system.rs`](C:/Users/clebs/Desktop/Rust/WinVoice/src-tauri/src/system.rs) prepara a arquitetura para executores Windows, Linux e macOS nas proximas fases
- [`main.py`](C:/Users/clebs/Desktop/Rust/WinVoice/main.py) e os demais arquivos Python sao o app legado

## Politica Web v1

Permitido:

- Abrir sites conhecidos da allowlist, como `YouTube` e `G1`
- Fazer pesquisas web seguras via Google
- Abrir URLs explicitas apenas se estiverem na allowlist e usarem `https`

Bloqueado:

- Cliques arbitrarios em paginas
- Preenchimento de formularios
- Fluxos multi-etapas em sites de terceiros
- URLs fora da allowlist
- Esquemas como `http`, `file`, `javascript` e similares

## Como Rodar

1. Instale as dependencias JS:

   ```bash
   npm install
   ```

2. Rode os testes do backend Rust:

   ```bash
   cargo test --manifest-path src-tauri/Cargo.toml
   ```

   Ou rode a suite completa da app:

   ```bash
   npm test
   ```

3. Inicie o app Tauri:

   ```bash
   npm run tauri dev
   ```

   Para voz real local, use os botoes de download na tela de configuracao.
   O app instala:
   - Vosk em `%LOCALAPPDATA%\\WinVoice\\models\\vosk-model-small-pt-0.3`
   - Whisper em `%LOCALAPPDATA%\\WinVoice\\models\\whisper\\ggml-base.bin`

   Se preferir configurar manualmente, defina um modelo Vosk:

   ```bash
   set WINVOICE_VOSK_MODEL_PATH=C:\caminho\para\vosk-model-small-pt-0.3
   ```

   Para Whisper local:

   ```bash
   set WINVOICE_STT_ENGINE=whisper
   set WINVOICE_WHISPER_MODEL_PATH=C:\caminho\para\ggml-base.bin
   ```

   Se quiser silenciar o TTS durante testes automatizados:

   ```bash
   set WINVOICE_TTS_MODE=silent
   ```

4. Rode o E2E da janela desktop real:

   ```bash
   cargo tauri build --debug --no-bundle --manifest-path src-tauri/Cargo.toml
   npm run test:e2e:desktop
   ```

## Comandos de Exemplo

- `abrir o youtube`
- `abrir o g1`
- `pesquisar por previsao do tempo em sao paulo`
- `abrir o site https://g1.globo.com`

Exemplos que devem ser recusados:

- `abrir o site http://g1.globo.com`
- `abrir o site https://example.com`
- `clique no botao de login`

## Configuracao Opcional

Se quiser abrir links em um navegador especifico, defina a variavel de ambiente `WINVOICE_BROWSER_PATH` apontando para o executavel do navegador. Sem isso, o sistema usa o navegador padrao do Windows.

Outras variaveis uteis:

- `WINVOICE_VOSK_MODEL_PATH`: caminho do modelo local do Vosk para o modo de voz real
- `WINVOICE_WHISPER_MODEL_PATH`: caminho do modelo local do Whisper para o modo de voz real
- `WINVOICE_STT_ENGINE`: seleciona `vosk` ou `whisper`
- `WINVOICE_HOTWORD`: altera a hotword padrao
- `WINVOICE_LANGUAGE`: mantem metadado de idioma do runtime
- `WINVOICE_TTS_MODE=silent`: desliga a fala sintetizada para testes automatizados

## Whisper no Windows

Para compilar o suporte a Whisper local em Windows a partir do codigo-fonte, o projeto precisa de LLVM/Clang disponivel no host de build para gerar bindings corretos do `whisper-rs`.

## Uso Residente

- Ao abrir o app, a janela principal mostra apenas configuracao e diagnostico
- Ao fechar a janela com `Fechar para bandeja` ativo, o processo continua em background
- O atalho global `Ctrl + Win + I` alterna a escuta
- Quando a hotword e detectada, o overlay no canto inferior direito mostra:
  - ouvindo comando
  - analisando
  - aguardando confirmacao
  - executando
  - concluido ou erro
- O overlay fecha sozinho 4 segundos depois do resultado final

## Verificacao

Os testes atuais cobrem:

- `abrir YouTube`
- `abrir G1 por URL`
- `pesquisar previsao do tempo`
- `abrir site nao permitido`
- `esquema nao permitido`
- `comando ambiguo recusado`
- parsing de confirmacao por voz
- fluxo positivo `computador -> abrir o youtube -> sim`
- fluxo negativo `computador -> pesquisar ... -> nao`
- rejeicao por voz para dominio fora da allowlist
- recuperacao de erro de TTS
- hidratacao da tela de configuracao com settings e diagnosticos
- salvamento de configuracao persistida
- toggle do listener em background
- renderizacao do overlay a partir do snapshot do runtime
- E2E desktop com janela real para a shell residente e o ciclo do overlay no fluxo de voz simulado

## Logs

O backend Rust grava eventos ricos em JSONL em `logs/winvoice.log` por padrao. Cada linha registra:

- timestamp em milissegundos
- evento
- status
- comando bruto
- comando normalizado
- tipo de acao reconhecida
- motivo de aceite, rejeicao ou falha

Eventos de voz relevantes:

- `voice.hotword.detected`
- `voice.command.transcribed`
- `voice.confirmation.accepted`
- `voice.confirmation.rejected`
- `voice.confirmation.unrecognized`
- `voice.tts.started`
- `voice.tts.finished`
- `voice.model.install.started`
- `voice.model.install.succeeded`
- `voice.model.install.failed`

Para sobrescrever o destino do log:

```bash
set WINVOICE_LOG_PATH=C:\caminho\para\winvoice.log
```

No E2E desktop, os artefatos ficam em `output/e2e/`:

- `winvoice-desktop-e2e.jsonl`
- `tauri-driver.stdout.log`
- `tauri-driver.stderr.log`
