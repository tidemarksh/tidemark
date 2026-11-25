# The tools that build the UEFI firmware of the AArch64 machine (EDK2's ArmVirtQemu, `cargo xtask firmware`): a cross
# compiler for aarch64 and the host's compiler for EDK2's BaseTools, the same every time (flake.lock pins them, the same
# nixpkgs as firmware/x86_64-q35). EDK2 itself is fetched by the task, at the commit it names, and built unmodified.
{
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/9996594bd38077de6a018ec17453ba3d99182787";

  outputs =
    { nixpkgs, ... }:
    let
      pkgs = nixpkgs.legacyPackages.x86_64-linux;
      cross = pkgs.pkgsCross.aarch64-multiplatform;
    in
    {
      devShells.x86_64-linux.default = pkgs.mkShell {
        packages = with pkgs; [
          acpica-tools
          bc
          gnumake
          libuuid
          python3
          cross.buildPackages.gcc
        ];
        # (EDK2 chooses its own code generation; the compiler wrappers' hardening flags are not for firmware)
        hardeningDisable = [ "all" ];
        NIX_CFLAGS_COMPILE = "-Wno-return-type -Wno-error=stringop-truncation";
        PYTHON_COMMAND = "python3";
        # EDK2's GCC toolchain finds the cross compiler by this prefix
        GCC_AARCH64_PREFIX = cross.stdenv.cc.targetPrefix;
      };
    };
}
