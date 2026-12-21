# 0004 wgpu em thread própria, cópia para a janela na v0.1

Data: 2026-12-20
Status: aceita (Q13)

## Contexto

O processamento roda na GPU com wgpu (Vulkan no Linux). A imagem pronta precisa chegar a um widget GTK4. O caminho sem cópia (DMA-BUF exportado pelo Vulkan e importado pelo GTK) é possível mas pede extensões e código de baixo nível.

## Decisão

- Uma thread de renderização com o dispositivo wgpu. A interface manda pedidos; vale só o mais recente: os intermediários são descartados e um trabalho em andamento é cancelado entre etapas.
- Na v0.1 a imagem de tela é lida de volta em 8 bits, no tamanho da tela, e entregue ao GTK como textura de memória.
- O caminho DMA-BUF só entra se a medida da meta de arrasto (16 ms) mostrar que a cópia é o que atrasa.
- Wayland primeiro; X11 pelo próprio GTK.

## Alternativas

| Alternativa | Por que não |
|---|---|
| DMA-BUF desde a v0.1 | Custo alto antes de saber se a cópia pesa. |
| `GtkGLArea` com OpenGL próprio | O pedido escolheu wgpu e WGSL. |
| Renderizar na CPU | Não atinge as metas com RAW de 24 MP. |

## Consequências

A exportação usa o mesmo pipeline em resolução cheia, sem passar pela janela. A thread de renderização é a única dona do dispositivo.
