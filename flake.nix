# Every tool the project is built and checked with, pinned once (flake.lock): `nix develop` for the code, the web UI,
# the tests and the external projects; `nix develop .#firmware` adds what builds the UEFI firmware (and .#kernel,
# .#modules, .#web: a part's tools alone, for the release's jobs). The tasks
# themselves (`cargo xtask ...`, pnpm) do not call Nix: they use the tools on PATH, so the same versions installed by
# hand work as well (README lists them).
{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/9996594bd38077de6a018ec17453ba3d99182787";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    { nixpkgs, rust-overlay, ... }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs {
        inherit system;
        overlays = [ rust-overlay.overlays.default ];
      };

      # Rust as rust-toolchain.toml names it (one place for its version, for rustup too)
      rust = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;

      # nixpkgs' lld with our change to wasm-ld (third_party/llvm): it reads the GNU ld linker scripts the Linux kernel
      # places its data with (third_party/linux)
      lld = pkgs.lld.overrideAttrs (old: {
        patches = (old.patches or [ ]) ++ [ ./third_party/llvm/wasm-ld-linker-script.patch ];
      });

      # Emscripten as its own project releases it (the binaries emsdk installs: LLVM, Binaryen and Emscripten built
      # together), not nixpkgs' build of it (another version, with another LLVM)
      emscripten =
        let
          version = "7.0.1";
          # emsdk's emscripten-releases-tags.json: the release's build
          build = "9146b21a8350e85c9934cf570f7a6ceb7470623b";
        in
        pkgs.stdenv.mkDerivation {
          pname = "emscripten-release";
          inherit version;
          src = pkgs.fetchurl {
            url = "https://storage.googleapis.com/webassembly/emscripten-releases-builds/linux/${build}/wasm-binaries.tar.xz";
            hash = "sha256-rrqy/6m3WNVtueQa36ywvwD5WACXDGT15qCudjEGa1w=";
          };
          sourceRoot = "install";
          nativeBuildInputs = [
            pkgs.autoPatchelfHook
            pkgs.makeWrapper
          ];
          buildInputs = [
            pkgs.zlib
            pkgs.stdenv.cc.cc.lib
          ];
          dontConfigure = true;
          dontBuild = true;
          # (the SDK keeps its layout; only Emscripten's commands go on PATH, not its LLVM, which targets wasm only)
          installPhase = ''
            sdk=$out/share/emscripten-sdk
            mkdir -p $sdk $out/bin
            cp -r bin lib emscripten $sdk/
            cat > $sdk/config <<EOF
            LLVM_ROOT = '$sdk/bin'
            BINARYEN_ROOT = '$sdk'
            EMSCRIPTEN_ROOT = '$sdk/emscripten'
            NODE_JS = '${pkgs.nodejs_26}/bin/node'
            EOF
            for c in emcc em++ emar emranlib em-config embuilder; do
              makeWrapper $sdk/emscripten/$c $out/bin/$c \
                --set EM_CONFIG $sdk/config \
                --prefix PATH : ${pkgs.python3}/bin \
                --run 'export EM_CACHE="''${EM_CACHE:-''${XDG_CACHE_HOME:-$HOME/.cache}/emscripten-${version}}"'
            done
          '';
        };

      # The tools, by what they build. The default shell has them all; the release's jobs (.github/workflows/npm.yml)
      # each take the shell of their part only, so that none waits for tools it does not use.

      # every task: Rust (xtask), git (the external projects are fetched with it)
      common = [
        rust
        pkgs.git
      ];
      # the Linux kernel for wasm (third_party/linux): clang, wasm-ld that reads linker scripts, Binaryen, which turns
      # the kernel built for a 64-bit memory into one for a 32-bit memory, and what Linux's build calls; ccache, which
      # the release's build keeps the compiler's results in
      kernelTools = [
        pkgs.clang
        pkgs.llvm
        lld
        pkgs.binaryen
        pkgs.bc
        pkgs.flex
        pkgs.bison
        pkgs.perl
        # (extract-cert, a tool of Linux's build: the kernel's keyrings; pkg-config finds this OpenSSL, not the host's)
        pkgs.openssl
        pkgs.pkg-config
        pkgs.ccache
        # (also the Rust bindings of C headers, cargo xtask bindings: unwrapped, as Nix's wrapper adds the host's
        # headers. Linux's configuration looks for it, with rustc, to say whether Rust is available: without it, the
        # same tree makes another kernel)
        pkgs.rust-bindgen-unwrapped
      ];
      # the modules (cargo xtask wasm, wasm user) and the GPU renderers' libraries (cargo xtask third-party): Emscripten,
      # the third_party projects' generated files (virglrenderer's, Mesa's), clang for ring's C in the download module
      moduleTools = [
        pkgs.nodejs_26
        (pkgs.python3.withPackages (ps: [ ps.pyyaml ps.mako ps.packaging ]))
        emscripten
        pkgs.clang
        pkgs.llvm
      ];
      # the web UI and the npm packages
      webTools = [
        pkgs.nodejs_26
        pkgs.pnpm_11
      ];
      # the rest of the default shell
      otherTools = [
        # the browser tests
        pkgs.chromium
        # the comparisons with QEMU (qemu-img, qemu-aarch64) and the test programs built for them
        pkgs.qemu-utils
        pkgs.qemu-user
      ];

      # C for wasm32-wasip1 (ring, in the download module; the kernel's clang too) and wasm32-unknown-unknown (zstd,
      # in the decoder module): the unwrapped clang, as Nix's wrapper is for the host
      wasmC = {
        CC_wasm32_wasip1 = "${pkgs.clang.cc}/bin/clang";
        CFLAGS_wasm32_wasip1 = "-resource-dir ${pkgs.clang}/resource-root";
        AR_wasm32_wasip1 = "${pkgs.llvm}/bin/llvm-ar";
        CC_wasm32_unknown_unknown = "${pkgs.clang.cc}/bin/clang";
        CFLAGS_wasm32_unknown_unknown = "-resource-dir ${pkgs.clang}/resource-root";
        AR_wasm32_unknown_unknown = "${pkgs.llvm}/bin/llvm-ar";
      };
    in
    {
      packages.${system} = {
        inherit emscripten;
        # (built here, not in nixpkgs' binary cache: the release's kernel jobs keep it in a binary cache of their own)
        inherit lld;
      };

      devShells.${system} = {
        default = pkgs.mkShell (
          {
            packages = pkgs.lib.unique (common ++ kernelTools ++ moduleTools ++ webTools ++ otherTools);
          }
          // wasmC
        );
        kernel = pkgs.mkShell ({ packages = common ++ kernelTools; } // wasmC);
        modules = pkgs.mkShell ({ packages = common ++ moduleTools; } // wasmC);
        web = pkgs.mkShell { packages = webTools; };

        # the firmware task (cargo xtask firmware) and EDK2's tools: its compiler for x86-64 (the host's, gcc), for
        # AArch64 and for RISC-V, assembler, ACPI compiler and Python (no other compiler on PATH, which EDK2's build
        # could pick up)
        firmware = pkgs.mkShell {
          packages = [
            rust
            pkgs.git
            pkgs.python3
            pkgs.acpica-tools
            pkgs.bc
            pkgs.gnumake
            pkgs.libuuid
            pkgs.nasm
            pkgs.pkgsCross.aarch64-multiplatform.buildPackages.gcc
            pkgs.pkgsCross.riscv64.buildPackages.gcc
          ];
          # (EDK2 chooses its own code generation; the compiler wrappers' hardening flags are not for firmware)
          hardeningDisable = [ "all" ];
          # as nixpkgs builds EDK2's BaseTools with this compiler
          NIX_CFLAGS_COMPILE = "-Wno-return-type -Wno-error=stringop-truncation";
          PYTHON_COMMAND = "python3";
          # EDK2's GCC toolchain finds the AArch64 compiler by this prefix
          GCC_AARCH64_PREFIX = pkgs.pkgsCross.aarch64-multiplatform.stdenv.cc.targetPrefix;
          GCC_RISCV64_PREFIX = pkgs.pkgsCross.riscv64.stdenv.cc.targetPrefix;
          # (the cross compilers' setups name themselves CC and CXX; EDK2's BaseTools are programs for this machine, made
          # with CC: the host's)
          shellHook = ''
            export CC=gcc CXX=g++
          '';
        };

        # the Code OSS task (cargo xtask code-oss): the Node.js its release builds with, and what its native modules
        # (built by its install, though the web bundle does not use them) compile and link with
        code-oss = pkgs.mkShell {
          packages = [
            rust
            pkgs.git
            pkgs.nodejs_24
            pkgs.python3
            pkgs.pkg-config
            pkgs.gnumake
            pkgs.gcc
            pkgs.libsecret
            pkgs.krb5
            pkgs.libx11
            pkgs.libxkbfile
          ];
        };
      };
    };
}
