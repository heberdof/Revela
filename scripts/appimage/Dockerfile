# The base the AppImage is built on: Ubuntu 24.04, so the AppImage asks for the C library 2.39 and no newer.
# Revela needs GTK 4.22, which Ubuntu 24.04 does not have: GTK and what it needs newer than Ubuntu's (GLib,
# Pango, HarfBuzz, Cairo, Wayland) are compiled here into /opt/revela, one layer each. libheif 1.17 (HEIC and
# HEIF) and its HEVC decoder are Ubuntu's. The build context is the folder of the files listed in `fontes`,
# already checked.
FROM ubuntu:24.04@sha256:b70dd3c4c01054b2d52f59986b17a9b070612a0a8eee1bc8a8dde885bd120e18

# JOBS (optional): how many compilers run at once; all the processors by default
ARG JOBS
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
      build-essential pkg-config python3 python3-pip python3-packaging ninja-build gettext git \
      ca-certificates xz-utils squashfs-tools file sassc \
      libffi-dev libpcre2-dev zlib1g-dev libmount-dev \
      libfontconfig-dev libfreetype-dev libfribidi-dev libthai-dev libpixman-1-dev libpng-dev \
      libxml2-dev libexpat1-dev libjpeg-dev libtiff-dev libgdk-pixbuf-2.0-dev libepoxy-dev \
      libgraphene-1.0-dev libxkbcommon-dev libdrm-dev libegl-dev libgl-dev libgles-dev \
      libx11-dev libxext-dev libxi-dev libxrandr-dev libxcursor-dev libxdamage-dev libxfixes-dev \
      libxinerama-dev libxrender-dev libxcb1-dev libxcb-render0-dev libxcb-shm0-dev \
      libheif-dev libheif-plugin-libde265 liblcms2-dev \
      adwaita-icon-theme hicolor-icon-theme \
    && rm -rf /var/lib/apt/lists/*

ENV PREFIX=/opt/revela
ENV PATH=/opt/revela/bin:/opt/rust/bin:$PATH \
    PKG_CONFIG_PATH=/opt/revela/lib/pkgconfig:/opt/revela/share/pkgconfig \
    LD_LIBRARY_PATH=/opt/revela/lib
# meson only builds what is already here
ENV MESON="meson setup --prefix=/opt/revela --libdir=lib --buildtype=release --wrap-mode=nodownload"

COPY meson-1.12.1-py3-none-any.whl /fontes/
RUN pip3 install --break-system-packages --no-index --no-deps /fontes/meson-1.12.1-py3-none-any.whl

COPY rust-1.100.1-x86_64-unknown-linux-gnu.tar.xz /fontes/
RUN cd /tmp && tar -xf /fontes/rust-1.100.1-x86_64-unknown-linux-gnu.tar.xz \
    && rust-1.100.1-x86_64-unknown-linux-gnu/install.sh --prefix=/opt/rust \
         --components=rustc,cargo,rust-std-x86_64-unknown-linux-gnu \
    && rm -rf /tmp/rust-*

COPY wayland-1.26.0.tar.xz /fontes/
RUN cd /tmp && tar -xf /fontes/wayland-1.26.0.tar.xz && cd wayland-1.26.0 \
    && $MESON build -Ddocumentation=false -Dtests=false && ninja -C build ${JOBS:+-j$JOBS} install && rm -rf /tmp/wayland-*

COPY wayland-protocols-1.50.tar.xz /fontes/
RUN cd /tmp && tar -xf /fontes/wayland-protocols-1.50.tar.xz && cd wayland-protocols-1.50 \
    && $MESON build -Dtests=false && ninja -C build ${JOBS:+-j$JOBS} install && rm -rf /tmp/wayland-protocols-*

COPY glib-2.88.4.tar.xz /fontes/
RUN cd /tmp && tar -xf /fontes/glib-2.88.4.tar.xz && cd glib-2.88.4 \
    && $MESON build -Dintrospection=disabled -Dtests=false -Dman-pages=disabled -Ddocumentation=false \
         -Dselinux=disabled -Dsysprof=disabled \
    && ninja -C build ${JOBS:+-j$JOBS} install && rm -rf /tmp/glib-*

COPY harfbuzz-15.2.0.tar.xz /fontes/
RUN cd /tmp && tar -xf /fontes/harfbuzz-15.2.0.tar.xz && cd harfbuzz-15.2.0 \
    && $MESON build -Dtests=disabled -Ddocs=disabled -Dintrospection=disabled -Dcairo=disabled \
         -Dfreetype=enabled -Dglib=enabled -Dgobject=enabled -Dicu=disabled -Dutilities=disabled \
    && ninja -C build ${JOBS:+-j$JOBS} install && rm -rf /tmp/harfbuzz-*

COPY cairo-1.18.6.tar.xz /fontes/
RUN cd /tmp && tar -xf /fontes/cairo-1.18.6.tar.xz && cd cairo-1.18.6 \
    && $MESON build -Dtests=disabled -Dgtk_doc=false -Dspectre=disabled -Dsymbol-lookup=disabled \
    && ninja -C build ${JOBS:+-j$JOBS} install && rm -rf /tmp/cairo-*

COPY pango-1.56.4.tar.xz /fontes/
RUN cd /tmp && tar -xf /fontes/pango-1.56.4.tar.xz && cd pango-1.56.4 \
    && $MESON build -Dintrospection=disabled -Dbuild-testsuite=false -Dbuild-examples=false \
         -Ddocumentation=false -Dman-pages=false \
    && ninja -C build ${JOBS:+-j$JOBS} install && rm -rf /tmp/pango-*

COPY gtk-4.22.5.tar.xz /fontes/
RUN cd /tmp && tar -xf /fontes/gtk-4.22.5.tar.xz && cd gtk-4.22.5 \
    && $MESON build -Dmedia-gstreamer=disabled -Dvulkan=disabled -Dintrospection=disabled \
         -Ddocumentation=false -Dman-pages=false -Dbuild-tests=false -Dbuild-testsuite=false \
         -Dbuild-examples=false -Dbuild-demos=false -Dprint-cups=disabled -Dcloudproviders=disabled \
         -Dsysprof=disabled -Dx11-backend=true -Dwayland-backend=true \
    && ninja -C build ${JOBS:+-j$JOBS} install && rm -rf /tmp/gtk-*

# the licences of what was compiled here, for the AppImage to carry
RUN for t in wayland-1.26.0 wayland-protocols-1.50 glib-2.88.4 harfbuzz-15.2.0 cairo-1.18.6 pango-1.56.4 \
      gtk-4.22.5; do \
      names=$(tar -tf /fontes/$t.tar.xz | grep -E "^$t/(COPYING[^/]*|LICENSES/.+)$") \
      && mkdir -p /opt/revela/share/licenses/$t \
      && tar -xf /fontes/$t.tar.xz -C /opt/revela/share/licenses/$t --strip-components=1 $names || exit 1; \
    done
