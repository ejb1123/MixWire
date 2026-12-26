{
  description = "MixWire: PipeWire virtual mixer and mic processor in Rust";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = { self, nixpkgs }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs { inherit system; };
      nativeDeps = with pkgs; [ pkg-config rustPlatform.bindgenHook makeWrapper ];
      libDeps = with pkgs; [ pipewire ];
      # Loaded at runtime by winit/glow (eframe GUI) via dlopen.
      guiRuntimeLibs = with pkgs; [
        libxkbcommon wayland fontconfig freetype vulkan-loader
        libx11 libxcursor libxi libxrandr
      ];
      # /run/opengl-driver first so libglvnd finds the NVIDIA EGL/GL ICD (hardware
      # rendering) instead of a Mesa libGL from the shell falling back to llvmpipe.
      guiLibPath = "/run/opengl-driver/lib:${pkgs.lib.makeLibraryPath guiRuntimeLibs}";
    in
    {
      packages.${system}.default = pkgs.rustPlatform.buildRustPackage {
        pname = "mixwire";
        version = "0.1.0";
        src = ./.;
        cargoLock.lockFile = ./Cargo.lock;
        nativeBuildInputs = nativeDeps;
        buildInputs = libDeps ++ guiRuntimeLibs;
        postInstall = ''
          install -Dm644 packaging/*.desktop -t "$out/share/applications"
          install -Dm644 packaging/*.svg -t "$out/share/icons/hicolor/scalable/apps"
        '';
        postFixup = ''
          wrapProgram $out/bin/mixwire --set MIXWIRE_LAUNCHER "$out/bin/mixwire" --prefix LD_LIBRARY_PATH : ${guiLibPath}
        '';
        meta.mainProgram = "mixwire";
      };

      devShells.${system}.default = pkgs.mkShell {
        nativeBuildInputs = nativeDeps ++ (with pkgs; [
          cargo rustc rustfmt clippy rust-analyzer patchelf squashfsTools
          cargo-flamegraph
          pulseaudio # pactl and parecord for the isolated policy test
          perf
          pipewire # pw-top, pw-dump, pw-link, pw-cli
        ]);
        buildInputs = libDeps ++ guiRuntimeLibs;
        RUST_SRC_PATH = "${pkgs.rustPlatform.rustLibSrc}";
        LD_LIBRARY_PATH = guiLibPath;
      };
    };
}
