"""Build a new consumer of the normalised archives produced by cargo package."""
import json
import os
import subprocess
import tarfile
import tempfile
from pathlib import Path


def main():
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--no-deps", "--format-version=1"], text=True
    ))
    target = Path(metadata["target_directory"])
    packages = {pkg["name"]: pkg["version"] for pkg in metadata["packages"]}
    with tempfile.TemporaryDirectory() as temporary:
        # Unpack the .crate archives that cargo package wrote. Cargo's own
        # unpacked verify copies live under the build directory, which need not
        # be the target directory (CARGO_BUILD_BUILD_DIR), so do not rely on them.
        unpacked = Path(temporary) / "archives"
        archives = {}
        for name in ("terraphim_file_search", "terraphim_router", "terraphim_middleware", "terraphim_service"):
            crate = target / "package" / f"{name}-{packages[name]}.crate"
            if not crate.is_file():
                raise FileNotFoundError(f"Run cargo package first to produce {crate}")
            with tarfile.open(crate) as archive:
                archive.extractall(unpacked, filter="data")
            package = unpacked / f"{name}-{packages[name]}"
            if not (package / "Cargo.toml").is_file():
                raise FileNotFoundError(f"{crate} did not unpack to {package}")
            archives[name] = json.dumps(str(package))

        consumer = Path(temporary) / "consumer"
        consumer.mkdir()
        (consumer / "Cargo.toml").write_text(
            '[package]\nname = "standalone-service-consumer"\nversion = "0.0.0"\nedition = "2021"\n'
            f'[dependencies]\nterraphim_service = {{ path = {archives["terraphim_service"]} }}\n'
            # Substitute only the unpublished archives. Terraphim and third-party
            # crates otherwise resolve from crates.io with a fresh lock, as for any
            # crates.io consumer (terraphim-ai#3720).
            f'[patch.crates-io]\nterraphim_file_search = {{ path = {archives["terraphim_file_search"]} }}\n'
            f'terraphim_router = {{ path = {archives["terraphim_router"]} }}\n'
            f'terraphim_middleware = {{ path = {archives["terraphim_middleware"]} }}\n'
        )
        (consumer / "src").mkdir()
        (consumer / "src/main.rs").write_text(
            'fn main() { println!("{}", std::any::type_name::<terraphim_service::TerraphimService>()); }\n'
        )
        env = {**os.environ, "CARGO_TARGET_DIR": str(target)}
        for args in (["generate-lockfile"], ["run", "--locked"]):
            subprocess.run(["cargo", *args, "--manifest-path", str(consumer / "Cargo.toml")],
                           env=env, check=True)


if __name__ == "__main__":
    main()
