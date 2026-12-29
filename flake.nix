{
  description = "OpenClip (Wayland / PipeWire / Hyprland) recorder and UI";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs = { self, nixpkgs }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system:
        f (import nixpkgs { inherit system; })
      );
    in
    {
      packages = forAllSystems (pkgs:
        let
          targetTriple = pkgs.stdenv.hostPlatform.rust.rustcTargetSpec;

          commonNativeBuildInputs = with pkgs; [
            pkg-config
            rustPlatform.bindgenHook
          ];

          commonBuildInputs = with pkgs; [
            ffmpeg
            pipewire
            # libEGL, for the pictures that stay on the graphics card.
            libglvnd
          ];

          openclipRecorder = pkgs.rustPlatform.buildRustPackage {
            pname = "openclip";
            version = "0.3.0";
            src = self;

            cargoLock = {
              lockFile = ./Cargo.lock;
            };

            cargoBuildFlags = [ "--bin" "openclip" ];
            cargoTestFlags = [ "--bin" "openclip" "--" "--skip" "dev_adapter" ];

            nativeBuildInputs = commonNativeBuildInputs;
            buildInputs = commonBuildInputs;

            meta = with pkgs.lib; {
              description = "OpenClip background replay recorder for Wayland/PipeWire";
              license = licenses.mit;
              platforms = platforms.linux;
              mainProgram = "openclip";
            };
          };

          openclipUiRaw = pkgs.rustPlatform.buildRustPackage {
            pname = "openclip-ui-unwrapped";
            version = "0.3.0";
            src = self;

            cargoLock = {
              lockFile = ./Cargo.lock;
            };

            cargoBuildType = null;
            doCheck = false;

            nativeBuildInputs = commonNativeBuildInputs;
            buildInputs = commonBuildInputs ++ [
              pkgs.libxkbcommon
            ];

            buildPhase = ''
              runHook preBuild
              cargo build \
                -j "$NIX_BUILD_CORES" \
                --target "${targetTriple}" \
                --offline \
                --profile gui \
                --features gui \
                --bin openclip-ui
              runHook postBuild
            '';

            installPhase = ''
              runHook preInstall
              mkdir -p $out/bin $out/share/applications
              bin=""
              for candidate in \
                "target/${targetTriple}/gui/openclip-ui" \
                "target/gui/openclip-ui" \
                "target/${targetTriple}/release/openclip-ui" \
                "target/release/openclip-ui"
              do
                if [ -x "$candidate" ]; then
                  bin="$candidate"
                  break
                fi
              done
              if [ -z "$bin" ]; then
                echo "error: could not find built openclip-ui binary in target/" >&2
                exit 1
              fi
              install -Dm755 "$bin" $out/bin/openclip-ui
              if [ -f assets/openclip-ui.desktop ]; then
                install -Dm644 assets/openclip-ui.desktop $out/share/applications/openclip-ui.desktop
              fi
              runHook postInstall
            '';

            meta = with pkgs.lib; {
              description = "OpenClip Wayland library and settings window";
              license = licenses.mit;
              platforms = platforms.linux;
              mainProgram = "openclip-ui";
            };
          };

          openclipUi = pkgs.symlinkJoin {
            name = "openclip-ui";
            paths = [ openclipUiRaw ];
            nativeBuildInputs = [ pkgs.makeWrapper ];
            postBuild = ''
              if [ -x "$out/bin/openclip-ui" ]; then
                wrapProgram "$out/bin/openclip-ui" \
                  --prefix PATH : "${openclipRecorder}/bin:${pkgs.xdg-utils}/bin"
              fi
            '';
            meta = openclipUiRaw.meta;
          };
        in
        {
          openclip = openclipRecorder;
          openclip-ui = openclipUi;
          default = pkgs.symlinkJoin {
            name = "openclip-suite";
            paths = [
              openclipRecorder
              openclipUi
            ];
            nativeBuildInputs = [ pkgs.makeWrapper ];
            postBuild = ''
              # curl loads the picture of a game for the Discord status.
              wrapProgram "$out/bin/openclip" \
                --prefix PATH : "${pkgs.xdg-utils}/bin:${pkgs.curl}/bin"
            '';
            meta = {
              description = "OpenClip recorder and Wayland UI for NixOS/Hyprland";
              license = pkgs.lib.licenses.mit;
              platforms = pkgs.lib.platforms.linux;
            };
          };
        }
      );

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          nativeBuildInputs = with pkgs; [
            rustc
            cargo
            pkg-config
            clang
            rustPlatform.bindgenHook
          ];
          buildInputs = with pkgs; [
            ffmpeg
            pipewire
            libxkbcommon
            libglvnd
          ];
          shellHook = ''
            export LIBCLANG_PATH="${pkgs.llvmPackages.libclang.lib}/lib"
          '';
        };
      });

      nixosModules.default = { config, lib, pkgs, ... }:
        let
          cfg = config.programs.openclip;
          pkg = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
        in
        {
          options.programs.openclip = {
            enable = lib.mkEnableOption "OpenClip recorder and Wayland UI";
          };

          config = lib.mkIf cfg.enable {
            programs.hyprland.enable = lib.mkDefault true;
            services.pipewire = {
              enable = lib.mkDefault true;
              pulse.enable = lib.mkDefault true;
            };
            hardware.graphics.enable = lib.mkDefault true;
            environment.systemPackages = [ pkg ];
          };
        };
    };
}
