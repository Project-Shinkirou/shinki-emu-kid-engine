"""Build the KID library. CoreKit owns closure resolution and staging."""
import argparse
import os
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[1]


def redist():
    if path := os.environ.get('VCToolsRedistDir'):
        return Path(path)
    finder = Path(os.environ['ProgramFiles(x86)']) / 'Microsoft Visual Studio/Installer/vswhere.exe'
    install = subprocess.check_output([
        finder, '-latest', '-products', '*', '-requires',
        'Microsoft.VisualStudio.Component.VC.Tools.x86.x64', '-property', 'installationPath',
    ], text=True).strip()
    versions = Path(install) / 'VC/Redist/MSVC'
    return max((p for p in versions.iterdir() if (p / 'x64').is_dir() and all(
        part.isdigit() for part in p.name.split('.'))), key=lambda p: tuple(map(int, p.name.split('.'))))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--target', required=True, choices=['x86_64-pc-windows-msvc'])
    parser.add_argument('--mode', required=True, choices=['standalone'])
    parser.add_argument('--out', required=True, type=Path)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ, VCToolsRedistDir=str(redist()))
    if path := env.get('GITHUB_ENV'):
        with open(path, 'a', encoding='utf-8') as output:
            print('VCToolsRedistDir=' + env['VCToolsRedistDir'], file=output)
    flags = ['--locked', '--target', args.target]
    subprocess.run(['cargo', 'test', *flags, '--workspace', '--lib', '--tests'], cwd=ROOT, env=env, check=True)
    with (args.out / 'cargo.jsonl').open('wb') as log:
        subprocess.run(['cargo', 'build', *flags, '--release', '--lib', '-p', 'kid-engine',
                        '--message-format=json'], cwd=ROOT, env=env, stdout=log, check=True)


if __name__ == '__main__':
    main()
