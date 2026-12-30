# syntax=docker/dockerfile:1.7
#
# vibesurfer as a container: the daemon with WebKitGTK 6 on a private
# Xvfb display, reachable over HTTP (/v1/render, /v1/tools, /v1/wire,
# /mcp). See docs/container.md.
#
# `vs` comes from the release tarball of VS_VERSION, checked against
# VS_SHA256 (the tag's checksums.txt):
#
#   docker build --build-arg VS_VERSION=v0.4.0 --build-arg VS_SHA256=<sha256> -t vibesurfer .
#
# or from a local Linux build of the same architecture, for development:
#
#   docker build --build-context vsbin=<dir containing vs> -t vibesurfer .
#
# Run (a token is required; the daemon refuses to serve HTTP without one):
#
#   docker run --rm -p 8080:8080 --shm-size=1g --read-only \
#     --tmpfs /tmp --tmpfs /var/lib/vibesurfer:uid=10001,gid=10001 \
#     -e VS_TOKEN="$(openssl rand -base64 32)" vibesurfer
#
# Ubuntu 24.04 is the system the release binary is built and tested on,
# and it ships WebKitGTK security updates to its LTS release. Rebuild
# the image to pick them up.

ARG UBUNTU=24.04

FROM ubuntu:${UBUNTU} AS vsbin
ARG VS_VERSION
ARG VS_SHA256
RUN set -eu; \
    if [ -z "${VS_VERSION:-}" ] || [ -z "${VS_SHA256:-}" ]; then \
      echo "set VS_VERSION and VS_SHA256, or pass --build-context vsbin=<dir>" >&2; exit 1; \
    fi; \
    apt-get update; \
    apt-get install -y --no-install-recommends ca-certificates curl; \
    curl -fsSLo /tmp/vs.tar.gz \
      "https://github.com/frane/vibesurfer/releases/download/${VS_VERSION}/vs-${VS_VERSION}-x86_64-unknown-linux-gnu.tar.gz"; \
    echo "${VS_SHA256}  /tmp/vs.tar.gz" | sha256sum -c -; \
    mkdir /tmp/vs; tar -xzf /tmp/vs.tar.gz -C /tmp/vs; \
    install -m 0755 /tmp/vs/vs /vs

# Symbols are dead weight in the image (the release binary carries
# them for backtraces): strip whatever `vsbin` provided.
FROM ubuntu:${UBUNTU} AS strip
RUN set -eu; apt-get update; apt-get install -y --no-install-recommends binutils
COPY --from=vsbin /vs /vs
RUN strip --strip-unneeded /vs

FROM ubuntu:${UBUNTU}

# Runtime only, kept small: WebKitGTK 6 and what it loads at run time
# (TLS through glib-networking, media through GStreamer's base plugins),
# the X server pages draw on, and bubblewrap for WebKit's own sandbox
# where the runtime allows it.
#
# Fonts: Liberation (metric-compatible with Arial, Times, Courier),
# DejaVu (Arabic, Hebrew and more), WenQuanYi Micro Hei for Chinese,
# Japanese and Korean (a few MB, against 90 MB for Noto CJK) and colour
# emoji. The fontconfig rules below make Liberation the default families,
# as a page asking for Arial expects, and take the emoji range from
# DejaVu, whose monochrome glyphs would otherwise win over colour emoji.
# Text and layout come out as on a desktop for nearly every page; glyph
# shapes differ from macOS, as on any Linux.
#
# Mesa and its LLVM (about 180 MB) stay: WebKit's web process aborts
# without an EGL display, even when it renders on the CPU.
#
# Removed after install, unused in a container: documentation, man pages
# and translations (copyright files stay), systemd and the D-Bus daemon
# (pulled in by dependencies; GTK_A11Y=none and no session bus), the
# Ubuntu icon themes beside Adwaita, and iso-codes' data.
RUN set -eu; \
    printf '%s\n' \
      'path-exclude=/usr/share/doc/*' \
      'path-include=/usr/share/doc/*/copyright' \
      'path-exclude=/usr/share/man/*' \
      'path-exclude=/usr/share/info/*' \
      'path-exclude=/usr/share/locale/*' \
      'path-exclude=/usr/share/gtk-doc/*' \
      > /etc/dpkg/dpkg.cfg.d/01-vibesurfer-slim; \
    apt-get update; \
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      libwebkitgtk-6.0-4 \
      glib-networking \
      gstreamer1.0-plugins-base \
      xvfb \
      xauth \
      bubblewrap \
      xdg-dbus-proxy \
      fonts-liberation2 \
      fonts-dejavu-core \
      fonts-wqy-microhei \
      fonts-noto-color-emoji \
      ca-certificates \
      tini; \
    dpkg --purge --force-depends \
      systemd-sysv systemd systemd-dev dbus-user-session dbus dbus-daemon \
      dbus-bin dbus-session-bus-common dbus-system-bus-common \
      libsystemd-shared libpam-systemd humanity-icon-theme ubuntu-mono; \
    rm -rf /usr/share/iso-codes /usr/share/xml/iso-codes \
      /var/lib/apt/lists/* /var/cache/apt/* /var/cache/debconf/*-old /var/log/*; \
    printf '%s\n' \
      '<?xml version="1.0"?>' \
      '<!DOCTYPE fontconfig SYSTEM "fonts.dtd">' \
      '<fontconfig>' \
      '  <match target="pattern"><test qual="any" name="family"><string>sans-serif</string></test><edit name="family" mode="prepend" binding="strong"><string>Liberation Sans</string></edit></match>' \
      '  <match target="pattern"><test qual="any" name="family"><string>serif</string></test><edit name="family" mode="prepend" binding="strong"><string>Liberation Serif</string></edit></match>' \
      '  <match target="pattern"><test qual="any" name="family"><string>monospace</string></test><edit name="family" mode="prepend" binding="strong"><string>Liberation Mono</string></edit></match>' \
      '  <match target="scan">' \
      '    <test name="family" compare="contains"><string>DejaVu</string></test>' \
      '    <edit name="charset" mode="assign"><minus><name>charset</name>' \
      '      <charset><range><int>0x1F000</int><int>0x1FAFF</int></range></charset>' \
      '    </minus></edit>' \
      '  </match>' \
      '</fontconfig>' > /etc/fonts/conf.d/49-vibesurfer.conf; \
    fc-cache -f >/dev/null; \
    groupadd --gid 10001 vs; \
    useradd --uid 10001 --gid 10001 --home-dir /var/lib/vibesurfer --no-create-home --shell /usr/sbin/nologin vs; \
    install -d -o 10001 -g 10001 -m 0700 /var/lib/vibesurfer

COPY --from=strip /vs /usr/local/bin/vs

LABEL org.opencontainers.image.source="https://github.com/frane/vibesurfer" \
      org.opencontainers.image.description="vibesurfer: a browser for LLMs, served over HTTP and MCP" \
      org.opencontainers.image.licenses="Apache-2.0"

# GTK_A11Y=none: no accessibility bus in the container. GDK_BACKEND=x11:
# the private Xvfb display, not Wayland. The DMA-BUF renderer needs a GPU.
ENV HOME=/var/lib/vibesurfer \
    GTK_A11Y=none \
    GDK_BACKEND=x11 \
    WEBKIT_DISABLE_DMABUF_RENDERER=1 \
    LANG=C.UTF-8

USER 10001:10001
WORKDIR /var/lib/vibesurfer
VOLUME ["/var/lib/vibesurfer"]
EXPOSE 8080

ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/vs", "--home", "/var/lib/vibesurfer", "serve"]
CMD ["--http", "0.0.0.0:8080", "--sandbox", "auto"]
