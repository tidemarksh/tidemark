# The tools that build the UEFI firmware of the x86-64 machine (EDK2's OVMF, `cargo xtask firmware`): the same
# compiler, assembler, ACPI compiler and Python every time (flake.lock pins them). EDK2 itself is fetched by the task,
# at the tag it names, and built unmodified.
{
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/9996594bd38077de6a018ec17453ba3d99182787";

  outputs =
    { nixpkgs, ... }:
    let
      pkgs = nixpkgs.legacyPackages.x86_64-linux;
    in
    {
      devShells.x86_64-linux.default = pkgs.mkShell {
        packages = with pkgs; [
          acpica-tools
          bc
          gnumake
          libuuid
          nasm
          python3
        ];
        # (EDK2 chooses its own code generation; the compiler wrapper's hardening flags are not for firmware)
        hardeningDisable = [ "all" ];
        # as nixpkgs builds EDK2's BaseTools with this compiler
        NIX_CFLAGS_COMPILE = "-Wno-return-type -Wno-error=stringop-truncation";
        PYTHON_COMMAND = "python3";
      };
    };
}
