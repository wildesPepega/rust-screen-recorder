# Build environment for release binaries. Debian 12 = old glibc (2.36), so the result also runs
# on newer distributions. FFmpeg and its encoder libraries are static and end up in the binary.
# Stays dynamic on purpose: glibc, libva, libdrm, PipeWire, PulseAudio (must match the system).
FROM rust:1-slim-bookworm
RUN apt-get update && apt-get install -y --no-install-recommends \
    curl ca-certificates xz-utils make cmake nasm g++ pkg-config libclang-dev \
    libva-dev libdrm-dev libpipewire-0.3-dev libpulse-dev libwayland-dev libxkbcommon-dev \
    libx264-dev libx265-dev libnuma-dev libvpx-dev libopus-dev

WORKDIR /src
# Headers only; the drivers are loaded at run time if the system has them.
RUN curl -fsSL -o nv-codec-headers.tgz https://github.com/FFmpeg/nv-codec-headers/archive/refs/tags/n12.2.72.0.tar.gz \
 && echo "dbeaec433d93b850714760282f1d0992b1254fc3b5a6cb7d76fc1340a1e47563  nv-codec-headers.tgz" | sha256sum -c \
 && mkdir nv-codec-headers && tar xzf nv-codec-headers.tgz -C nv-codec-headers --strip-components=1 && make -C nv-codec-headers install PREFIX=/opt/ffmpeg \
 && curl -fsSL -o Vulkan-Headers.tgz https://github.com/KhronosGroup/Vulkan-Headers/archive/refs/tags/vulkan-sdk-1.4.350.0.tar.gz \
 && echo "70270d10bf2c1e074a06ee37a50b75d332993d1b80a1d9526eeed2da6d82ed22  Vulkan-Headers.tgz" | sha256sum -c \
 && mkdir Vulkan-Headers && tar xzf Vulkan-Headers.tgz -C Vulkan-Headers --strip-components=1 && cmake -S Vulkan-Headers -B vkh -DCMAKE_INSTALL_PREFIX=/opt/ffmpeg && cmake --install vkh \
 && printf 'Name: vulkan\nDescription: headers\nVersion: 1.4.350\nCflags: -I/opt/ffmpeg/include\nLibs:\n' > /opt/ffmpeg/lib/pkgconfig/vulkan.pc \
 && curl -fsSL -o AMF.tgz https://github.com/GPUOpen-LibrariesAndSDKs/AMF/releases/download/v1.5.3/AMF-headers-v1.5.3.tar.gz \
 && echo "0f521ad98041f8001147cded4a660127f18b1c27a801a5cd691bda1fa48381be  AMF.tgz" | sha256sum -c \
 && mkdir AMF && tar xzf AMF.tgz -C AMF && cp -r AMF/amf-headers-v1.5.3/AMF /opt/ffmpeg/include/AMF
# Intel QSV dispatcher (static; loads the driver at run time)
RUN curl -fsSL -o vpl.tar.gz https://github.com/intel/libvpl/archive/refs/tags/v2023.4.0.tar.gz \
 && echo "978398c7bb1665a6ad7a1a15cc57dc0204608e56c88436e376b717320a9e63fd  vpl.tar.gz" | sha256sum -c \
 && mkdir libvpl && tar xzf vpl.tar.gz -C libvpl --strip-components=1 && cmake -S libvpl -B vpl -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/opt/ffmpeg -DCMAKE_INSTALL_LIBDIR=lib -DBUILD_SHARED_LIBS=OFF -DBUILD_TOOLS=OFF -DBUILD_EXAMPLES=OFF -DBUILD_TESTS=OFF -DBUILD_PREVIEW=OFF -DINSTALL_EXAMPLE_CODE=OFF && cmake --build vpl -j"$(nproc)" && cmake --install vpl

# SVT-AV1 (Debian has no static library)
RUN curl -fsSL -o svt.tar.gz https://gitlab.com/AOMediaCodec/SVT-AV1/-/archive/v3.1.2/SVT-AV1-v3.1.2.tar.gz \
 && echo "d0d73bfea42fdcc1222272bf2b0e2319e9df5574721298090c3d28315586ecb1  svt.tar.gz" | sha256sum -c \
 && mkdir svt && tar xzf svt.tar.gz -C svt --strip-components=1 \
 && cmake -S svt -B svtb -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/opt/ffmpeg -DCMAKE_INSTALL_LIBDIR=lib -DBUILD_SHARED_LIBS=OFF -DBUILD_APPS=OFF -DBUILD_TESTING=OFF -DSVT_AV1_LTO=OFF -DCMAKE_POSITION_INDEPENDENT_CODE=ON \
 && cmake --build svtb -j"$(nproc)" && cmake --install svtb

ENV PKG_CONFIG_PATH=/opt/ffmpeg/lib/pkgconfig
RUN curl -fsSLO https://ffmpeg.org/releases/ffmpeg-9.1.tar.xz \
 && echo "1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433  ffmpeg-9.1.tar.xz" | sha256sum -c \
 && tar xf ffmpeg-9.1.tar.xz && cd ffmpeg-9.1 \
 && { ./configure --prefix=/opt/ffmpeg --pkg-config-flags=--static --enable-static --disable-shared --enable-pic \
      --disable-autodetect --disable-doc --disable-debug --disable-network --disable-ffplay --disable-ffprobe \
      --enable-gpl --enable-version3 --extra-cflags=-I/opt/ffmpeg/include --extra-libs="-lstdc++ -lm -lpthread" \
      --enable-vaapi --enable-libdrm --enable-vulkan --enable-ffnvcodec --enable-nvenc --enable-amf --enable-libvpl \
      --enable-libx264 --enable-libx265 --enable-libsvtav1 --enable-libvpx --enable-libopus --enable-libpulse \
    || { tail -30 ffbuild/config.log; exit 1; }; } \
 && make -j"$(nproc)" && make install
# The ffmpeg program as one object: main() renamed, everything else private.
RUN cd ffmpeg-9.1 && ld -r -o /tmp/f.o $(find fftools -name '*.o' ! -name 'ffprobe*' ! -name 'ffplay*') \
 && objcopy --redefine-sym main=rsr_ffmpeg_main /tmp/f.o && objcopy --keep-global-symbol=rsr_ffmpeg_main /tmp/f.o \
 && ar rcs /opt/ffmpeg/lib/libfftools.a /tmp/f.o \
 && (cd /usr/lib/x86_64-linux-gnu && cp libx264.a libx265.a libnuma.a libvpx.a libopus.a /opt/ffmpeg/lib/) && cp "$(g++ -print-file-name=libstdc++.a)" /opt/ffmpeg/lib/
# For the tests, which draw text.
RUN apt-get install -y --no-install-recommends fontconfig fonts-dejavu-core
ENV RSR_FFMPEG_DIR=/opt/ffmpeg
WORKDIR /work
