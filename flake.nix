{
  description = "Native Rust overview shell for Niri";
  inputs.nixpkgs.url = "nixpkgs/nixpkgs-unstable";

  outputs = { self, nixpkgs }: let
    systems = [ "x86_64-linux" "aarch64-linux" ];
    eachSystem = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    makePackage = pkgs: pkgs.rustPlatform.buildRustPackage {
      pname = "astal-shell";
      version = "0.2.0";
      src = pkgs.lib.fileset.toSource {
        root = ./.;
        fileset = pkgs.lib.fileset.unions [
          ./Cargo.toml ./Cargo.lock ./src ./notifd ./LICENSE
        ];
      };
      cargoLock.lockFile = ./Cargo.lock;
      cargoBuildFlags = [ "-p" "astal-shell" ];
      cargoTestFlags = [ "-p" "astal-shell" ];
      nativeBuildInputs = with pkgs; [ pkg-config wrapGAppsHook4 ];
      buildInputs = with pkgs; [ gtk4 gtk4-layer-shell ];
      # Preserve the session's XDG_DATA_DIRS (including Home Manager's icon
      # packages). Adwaita is only a fallback, never a forced theme.
      preFixup = ''
        gappsWrapperArgs+=(
          --prefix PATH : ${pkgs.lib.makeBinPath [ pkgs.bash pkgs.curl pkgs.pipewire pkgs.wireplumber pkgs.brightnessctl pkgs.systemd pkgs.niri ]}
          --suffix XDG_DATA_DIRS : ${pkgs.adwaita-icon-theme}/share
        )
      '';
      meta = with pkgs.lib; {
        description = "Rust GTK4 overview shell for Niri";
        license = licenses.gpl3Only;
        platforms = platforms.linux;
        mainProgram = "astal-shell";
      };
    };
    makeNotifdPackage = pkgs: pkgs.rustPlatform.buildRustPackage {
      pname = "astal-notifd";
      version = "0.2.0";
      src = pkgs.lib.fileset.toSource {
        root = ./.;
        fileset = pkgs.lib.fileset.unions [
          ./Cargo.toml ./Cargo.lock ./src ./notifd ./LICENSE
        ];
      };
      cargoLock.lockFile = ./Cargo.lock;
      cargoBuildFlags = [ "-p" "astal-notifd" ];
      cargoTestFlags = [ "-p" "astal-notifd" ];
      nativeBuildInputs = with pkgs; [ pkg-config ];
      buildInputs = with pkgs; [ glib dbus ];
      meta = with pkgs.lib; {
        description = "Lightweight headless freedesktop notification daemon for Astal Shell";
        license = licenses.gpl3Only;
        platforms = platforms.linux;
        mainProgram = "astal-notifd";
      };
    };
  in {
    packages = eachSystem (pkgs: {
      default = makePackage pkgs;
      astal-shell = makePackage pkgs;
      astal-notifd = makeNotifdPackage pkgs;
    });
    apps = eachSystem (pkgs: {
      default = {
        type = "app";
        program = "${self.packages.${pkgs.stdenv.hostPlatform.system}.default}/bin/astal-shell";
      };
      astal-notifd = {
        type = "app";
        program = "${self.packages.${pkgs.stdenv.hostPlatform.system}.astal-notifd}/bin/astal-notifd";
      };
    });
    devShells = eachSystem (pkgs: {
      default = pkgs.mkShell {
        packages = with pkgs; [
          rustc cargo rustfmt clippy pkg-config gtk4 gtk4-layer-shell
          dbus wayland niri curl brightnessctl pipewire wireplumber ripgrep
        ];
        RUST_BACKTRACE = "1";
        shellHook = ''
          export XDG_DATA_DIRS="''${XDG_DATA_DIRS:-/usr/local/share:/usr/share}:${pkgs.adwaita-icon-theme}/share"
        '';
      };
    });
    checks = eachSystem (pkgs: {
      build = makePackage pkgs;
      notifd = makeNotifdPackage pkgs;
    });
    overlays.default = final: prev: {
      astal-shell = makePackage final;
      astal-notifd = makeNotifdPackage final;
    };
    homeManagerModules.default = import ./home-manager.nix self;
    homeManagerModules.notifd = import ./notifd-home-manager.nix self;
  };
}
