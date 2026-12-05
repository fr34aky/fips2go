# The environment fips2go's release APKs are built in (repro/README.md).
#
# Every tool that shapes the APK is pinned by version and checksum, and the
# source is built at fixed paths, so the same commit gives the same
# unsigned APKs on any machine: the publisher signs what it built here, and
# anyone can build the same commit here and compare. The Debian packages are
# not pinned (git, unzip, apksigcopier, and gcc, which links only cargo's
# build scripts, programs run during the build; Android code is compiled and
# linked by the NDK): none of them writes a byte of an APK.
# Changing a pin changes what a release is built with, so it goes with a
# release, never between one and its rebuild.

FROM debian@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates curl git unzip python3 apksigcopier gcc libc6-dev \
    && rm -rf /var/lib/apt/lists/*

# Downloads a file and refuses it unless it has the given SHA-256.
RUN printf '#!/bin/sh\nset -e\ncurl -fsSL --retry 3 -o "$3" "$1"\necho "$2  $3" | sha256sum -c -\n' \
        > /usr/local/bin/fetch && chmod +x /usr/local/bin/fetch

# JDK 17 (Eclipse Temurin), which runs Gradle, kotlinc and javac.
RUN fetch https://github.com/adoptium/temurin17-binaries/releases/download/jdk-17.0.21.1%2B2/OpenJDK17U-jdk_x64_linux_hotspot_17.0.21.1_2.tar.gz \
        0b0ac5eab6db6abaec68c9913bcddb31321e5da411c45073d520d9c125e6f7b4 /tmp/jdk.tgz \
    && mkdir /opt/jdk && tar -xzf /tmp/jdk.tgz -C /opt/jdk --strip-components=1 && rm /tmp/jdk.tgz
ENV JAVA_HOME=/opt/jdk

# Gradle 8.7, as on the workstation (CLAUDE.md); the project has no wrapper.
RUN fetch https://services.gradle.org/distributions/gradle-8.7-bin.zip \
        544c35d6bd849ae8a5ed0bcea39ba677dc40f49df7d1835561582da2009b961d /tmp/gradle.zip \
    && unzip -q /tmp/gradle.zip -d /opt && mv /opt/gradle-8.7 /opt/gradle && rm /tmp/gradle.zip

# Android SDK: compile against platform 34. Google publishes SHA-1 for its
# archives (repository2-3.xml); these SHA-256 are of the archives whose
# SHA-1 matched. sdkmanager fetches the platform itself, so its revision is
# checked after the fact. platform-tools (adb) write nothing into an APK,
# but the Android Gradle plugin fetches them during a build when they are
# missing, and a build fetches no tools.
ENV ANDROID_HOME=/opt/android-sdk
RUN fetch https://dl.google.com/android/repository/commandlinetools-linux-17093898_latest.zip \
        c71a5ad028f8cd0ed744b0876beb0007f93d082a7ba3e215685bb2b6420da9d3 /tmp/tools.zip \
    && mkdir -p $ANDROID_HOME/cmdline-tools && unzip -q /tmp/tools.zip -d /tmp/tools \
    && mv /tmp/tools/cmdline-tools $ANDROID_HOME/cmdline-tools/latest && rm -r /tmp/tools /tmp/tools.zip \
    && yes | $ANDROID_HOME/cmdline-tools/latest/bin/sdkmanager --licenses > /dev/null \
    && $ANDROID_HOME/cmdline-tools/latest/bin/sdkmanager "platforms;android-34" "build-tools;34.0.0" \
        platform-tools > /dev/null \
    && grep -qx 'Pkg.Revision=3' $ANDROID_HOME/platforms/android-34/source.properties

# NDK r27c (27.2.12479018): links the native library and strips it.
RUN fetch https://dl.google.com/android/repository/android-ndk-r27c-linux.zip \
        59c2f6dc96743b5daf5d1626684640b20a6bd2b1d85b13156b90333741bad5cc /tmp/ndk.zip \
    && unzip -q /tmp/ndk.zip -d /opt && rm /tmp/ndk.zip
ENV FIPS_NDK_HOME=/opt/android-ndk-r27c

# Rust 1.94.1 (rust-toolchain.toml) with the three Android targets; rustup
# checks each component against the release manifest's own checksums.
ENV RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo
RUN fetch https://static.rust-lang.org/rustup/archive/1.29.3/x86_64-unknown-linux-gnu/rustup-init \
        b1c8cb14e30889e7e2999e6b69e62d9e9b9ffc0f4df8180564d306d9680e6c55 /tmp/rustup-init \
    && chmod +x /tmp/rustup-init \
    && /tmp/rustup-init -y --no-modify-path --profile minimal --default-toolchain 1.94.1 \
        --target aarch64-linux-android,armv7-linux-androideabi,x86_64-linux-android \
    && rm /tmp/rustup-init

ENV PATH=/opt/cargo/bin:/opt/gradle/bin:/opt/jdk/bin:$ANDROID_HOME/build-tools/34.0.0:$PATH \
    GRADLE_USER_HOME=/opt/gradle-home HOME=/root

COPY build.sh /usr/local/bin/fips2go-build
ENTRYPOINT ["/usr/local/bin/fips2go-build"]
