{
  description = "soramux — distributed multi-agent coding orchestrator";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
  };

  outputs = { self, nixpkgs, flake-utils }:
    flake-utils.lib.eachDefaultSystem (system:
      let
        pkgs = import nixpkgs { inherit system; };
      in
      {
        packages.default = pkgs.rustPlatform.buildRustPackage {
          pname = "soramux";
          version = "0.2.0";
          src = ./.;
          cargoLock.lockFile = ./Cargo.lock;
          nativeBuildInputs = with pkgs; [ cmake perl pkg-config ];
          buildFeatures = [ "soramux-daemon/embed-web" ];
          cargoBuildFlags = [ "-p" "soramux-daemon" "-p" "soramux-cli" ];
          doCheck = false;
        };

        devShells.default = pkgs.mkShell {
          packages = with pkgs; [
            cargo
            rustc
            rustfmt
            clippy
            cmake
            nodejs_24
            pnpm
            protobuf
            buf
          ];
        };
      }
    );
}
