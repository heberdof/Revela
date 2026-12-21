# Revela

Editor de fotos para arquivos RAW de câmera e para os formatos comuns de imagem. É o editor de fotos padrão do KoemaOS e roda em qualquer distribuição Linux com GTK 4 e Vulkan. O arquivo original nunca muda: os ajustes ficam guardados numa pasta oculta `.revela`, dentro da pasta da foto.

[English below](#english)

![O Revela no tema escuro, com o look Vivo](data/capturas/revela-escuro.png)

![O Revela no tema claro, com o look Mel](data/capturas/revela-claro.png)

## O que ele faz

- **Abre** RAW das câmeras mais comuns (DNG, CR2, CR3, NEF, ARW, RAF, ORF, RW2 e outros) e também JPEG, PNG, TIFF, WebP e HEIC.
- **Revela** com Luz, Cor, Curva, HSL, Color grading, Detalhe e Efeitos (vinheta e grão), na placa de vídeo.
- **28 looks** em sete famílias (Clássico, Quente, Frio, Desbotado, Cinema, Noite e Preto e branco), cada um com a sua Intensidade.
- **Auto**, que ajusta a luz e a cor pela própria foto.
- **Recorte e endireitar**, antes e depois, vista dividida, histograma, desfazer e refazer.
- **Exporta** em JPEG, PNG ou TIFF (8 ou 16 bits). JPEG e PNG levam os dados da câmera; a localização (GPS) sai da foto, a menos que você peça para manter.
- **Segue o tema** claro ou escuro do sistema: no KoemaOS, o tema e as opções de acessibilidade do Koema; nas outras distribuições, a preferência clara ou escura da área de trabalho. Em volta da foto fica sempre um cinza neutro, para a moldura não enganar o olho na cor.
- **Fala** português, inglês e espanhol.

Os termos estão em [`GLOSSARY.md`](GLOSSARY.md) e as decisões de projeto em [`docs/adr/`](docs/adr/).

## Atalhos

| Tecla | O que faz |
|---|---|
| Ctrl O | Abrir uma foto |
| Ctrl E | Exportar |
| Ctrl Z / Ctrl Shift Z | Desfazer / refazer |
| A | Auto |
| R | Recortar e endireitar (Enter aplica, Esc cancela) |
| Espaço | Antes e depois (segurar mostra o original só enquanto segura) |
| Y | Vista dividida, antes e depois |
| Z | Ampliar ou caber na janela |
| L | Ir aos looks (← → ↑ ↓ passam de um look a outro) |
| H | Mostrar ou esconder o histograma |
| G | Voltar à Biblioteca (a grade das fotos das pastas) |
| ← → | A foto vizinha da faixa de miniaturas (um controle com o foco fica com as setas dele) |
| 1 a 5, 0, P, X, U, 6 a 9 | Marcar a foto aberta, como na Biblioteca, sem passar para a próxima |
| T | Mostrar ou esconder a faixa de miniaturas (o Revela lembra) |
| C | O Cull sobre as fotos da faixa |

Na Biblioteca (os atalhos da Revelar não valem ali):

| Tecla | O que faz |
|---|---|
| Duplo clique, Enter | Abrir a foto em Revelar |
| 1 a 5, 0 | Dar estrelas, tirar as estrelas |
| P, X, U | Escolher, rejeitar, tirar a marca |
| 6, 7, 8, 9 | Etiqueta vermelha, amarela, verde, azul (a roxa fica no menu da foto, botão direito) |
| Ctrl A | Selecionar todas |
| C | O Cull: as fotos selecionadas, uma por vez, grandes (com uma só ou nenhuma selecionada, todas as da grade, a partir dela) |

No Cull, cada tecla de marcar grava e passa para a próxima foto (na última, grava e fica); ← → andam sem marcar; Esc ou C voltam. A foto rejeitada continua na sequência.

As teclas valem para todas as fotos selecionadas (Ctrl ou Shift com o clique). O Revela guarda as marcas no arquivo de ajustes de cada foto, na pasta oculta `.revela`, e nunca apaga uma foto.

Dê um duplo clique numa barra para ela voltar ao padrão.

## Instalar

- **KoemaOS:** o Revela já vem instalado (pacote `koema-revela`).
- **Arch Linux e derivadas:** a receita do pacote está em [`pacote/arch/`](pacote/arch/PKGBUILD). Ela compila uma versão publicada do Revela:

  ```
  cd pacote/arch
  makepkg -si
  ```

- **Outras distribuições:** baixe o AppImage ou o Flatpak na [página de versões](../../releases). Os dois precisam de uma placa de vídeo com Vulkan.
  - **AppImage:** confira a soma (`sha256sum -c Revela-<versão>-x86_64.AppImage.sha256`), dê permissão de execução (`chmod +x Revela-<versão>-x86_64.AppImage`) e abra. Ele pede a biblioteca C 2.39 ou mais nova (Ubuntu 24.04, Debian 13, Fedora 40 ou mais novos).
  - **Flatpak:** `flatpak install --user Revela-<versão>-x86_64.flatpak`. O Flatpak busca no Flathub o GNOME 51, sobre o qual ele roda.
- **Montar os pacotes:** o AppImage com `scripts/appimage.sh` e o Flatpak com a receita `flatpak/org.koema.Revela.yml`.

## Compilar e testar

É preciso: Rust 1.93 ou mais novo; GTK 4.22 ou mais novo; libheif 1.17 ou mais novo; um driver Vulkan para a placa de vídeo; gettext; `pkg-config`.

```
cargo build --locked
cargo test --locked
```

Os testes que usam a placa de vídeo se pulam sozinhos quando não há uma.

## Licença

GPL-3.0 ou posterior. O texto está em [`LICENSE`](LICENSE).

Os arquivos RAW são lidos pelo FlashRaw (MIT ou Apache-2.0), uma dependência baixada pelo Cargo.

A foto das capturas é *Ciucaș Peak, Romania*, de David Marcu, em domínio público (CC0), tirada do Wikimedia Commons.

---

<details id="english">
<summary><strong>English</strong></summary>

## Revela

A photo editor for camera RAW files and the common image formats. It is the default photo editor of KoemaOS and runs on any Linux distribution with GTK 4 and Vulkan. The original file never changes: the edits are kept in a hidden `.revela` folder, inside the photo's folder.

### What it does

- **Opens** RAW files from the most common cameras (DNG, CR2, CR3, NEF, ARW, RAF, ORF, RW2 and others), and also JPEG, PNG, TIFF, WebP and HEIC.
- **Develops** with Light, Colour, Curve, HSL, Colour grading, Detail and Effects (vignette and grain), on the graphics card.
- **28 looks** in seven families (Classic, Warm, Cool, Faded, Cinema, Night and Black and white), each with its own Intensity.
- **Auto**, which sets the light and colour from the photo itself.
- **Crop and straighten**, before and after, split view, histogram, undo and redo.
- **Exports** to JPEG, PNG or TIFF (8 or 16 bits). JPEG and PNG carry the camera data; the location (GPS) is left out unless you ask to keep it.
- **Follows** the light or dark theme of the system: on KoemaOS, Koema's theme and accessibility options; on other distributions, the desktop's light or dark preference. Around the photo there is always a neutral grey, so the frame does not fool the eye about colour.
- **Speaks** Portuguese, English and Spanish.

The terms are in [`GLOSSARY.md`](GLOSSARY.md) and the design decisions in [`docs/adr/`](docs/adr/) (in Portuguese).

### Shortcuts

| Key | What it does |
|---|---|
| Ctrl O | Open a photo |
| Ctrl E | Export |
| Ctrl Z / Ctrl Shift Z | Undo / redo |
| A | Auto |
| R | Crop and straighten (Enter applies, Esc cancels) |
| Space | Before and after (holding it shows the original only while held) |
| Y | Split view, before and after |
| Z | Zoom in or fit the window |
| L | Go to the looks (← → ↑ ↓ move from one look to another) |
| H | Show or hide the histogram |
| G | Back to the Library (the grid of the photos in the folders) |
| ← → | The neighbouring photo in the thumbnail strip (a focused control keeps its own arrows) |
| 1 to 5, 0, P, X, U, 6 to 9 | Mark the open photo, as in the Library, without moving on |
| T | Show or hide the thumbnail strip (Revela remembers) |
| C | The Cull over the strip's photos |

In the Library (the Develop shortcuts do not apply there):

| Key | What it does |
|---|---|
| Double-click, Enter | Open the photo in Develop |
| 1 to 5, 0 | Give stars, clear the stars |
| P, X, U | Pick, reject, clear the mark |
| 6, 7, 8, 9 | Red, yellow, green, blue label (purple is in the photo's menu, right button) |
| Ctrl A | Select all |
| C | The Cull: the selected photos, one at a time, large (with one or none selected, all the grid's, starting from it) |

In the Cull each marking key writes the mark and moves on to the next photo (on the last one it writes and stays); ← → walk without marking; Esc or C go back. A rejected photo stays in the sequence.

The keys apply to every selected photo (Ctrl or Shift with the click). Revela keeps the marks in each photo's edits file, in the hidden `.revela` folder, and never deletes a photo.

Double-click a slider to put it back to its default.

### Install

- **KoemaOS:** Revela comes installed (package `koema-revela`).
- **Arch Linux and derivatives:** the package recipe is in [`pacote/arch/`](pacote/arch/PKGBUILD). It builds a published release of Revela:

  ```
  cd pacote/arch
  makepkg -si
  ```

- **Other distributions:** download the AppImage or the Flatpak from the [releases page](../../releases). Both need a graphics card with Vulkan.
  - **AppImage:** check the sum (`sha256sum -c Revela-<version>-x86_64.AppImage.sha256`), make it executable (`chmod +x Revela-<version>-x86_64.AppImage`) and open it. It asks for the C library 2.39 or newer (Ubuntu 24.04, Debian 13, Fedora 40 or newer).
  - **Flatpak:** `flatpak install --user Revela-<version>-x86_64.flatpak`. Flatpak fetches from Flathub GNOME 51, which it runs on.
- **Building the packages:** the AppImage with `scripts/appimage.sh` and the Flatpak with the recipe `flatpak/org.koema.Revela.yml`.

### Build and test

You need: Rust 1.93 or newer; GTK 4.22 or newer; libheif 1.17 or newer; a Vulkan driver for the graphics card; gettext; `pkg-config`.

```
cargo build --locked
cargo test --locked
```

The tests that use the graphics card skip themselves when there is none.

### Licence

GPL-3.0 or later. The text is in [`LICENSE`](LICENSE).

RAW files are read by FlashRaw (MIT or Apache-2.0), a dependency fetched by Cargo.

The photo in the screenshots is *Ciucaș Peak, Romania* by David Marcu, in the public domain (CC0), from Wikimedia Commons.

</details>
