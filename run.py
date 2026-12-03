import os
import sys
import faulthandler
from datetime import datetime
from pathlib import Path
import subprocess
from dotenv import load_dotenv
import glob

# Under pythonw there is no console: stdout/stderr are None and any traceback
# vanishes. Route both to a log file so a silent exit leaves evidence.
if sys.stdout is None or sys.stderr is None:
    _log_dir = Path(__file__).resolve().parent / 'logs'
    _log_dir.mkdir(exist_ok=True)
    _log_path = _log_dir / 'ww.log'
    if _log_path.exists() and _log_path.stat().st_size > 5_000_000:
        _log_path.write_text('', encoding='utf-8')
    _log = open(_log_path, 'a', buffering=1, encoding='utf-8', errors='replace')
    _log.write(f'=== WhisperWriter start {datetime.now():%Y-%m-%d %H:%M:%S} pid {os.getpid()} ===\n')
    sys.stdout = _log
    sys.stderr = _log
faulthandler.enable()

def set_cuda_paths():
    """Set up CUDA paths for GPU support."""
    try:
        cuda_base_path = r"C:\Program Files\NVIDIA GPU Computing Toolkit\CUDA"
        if os.path.exists(cuda_base_path):
            cuda_versions = glob.glob(os.path.join(cuda_base_path, "v12.*"))
            cuda_versions.sort(key=lambda x: [int(n) for n in x.split('v')[1].split('.')], reverse=True)
            
            if cuda_versions:
                system_cuda_path = cuda_versions[0]
                cuda_version = os.path.basename(system_cuda_path)[1:]
                print(f'Found system CUDA version: {cuda_version}')
                
                paths_to_add = [
                    os.path.join(system_cuda_path, 'bin'),
                    os.path.join(system_cuda_path, 'libnvvp'),
                ]
                
                cudnn_path = os.path.join(system_cuda_path, 'cudnn')
                if os.path.exists(cudnn_path):
                    paths_to_add.append(os.path.join(cudnn_path, 'bin'))
                
                print(f'Using system CUDA from: {system_cuda_path}')
            else:
                print('No CUDA 12.x installation found in system')
                return check_bundled_cuda()
        else:
            print('NVIDIA CUDA Toolkit folder not found')
            return check_bundled_cuda()
            
        env_vars = ['CUDA_PATH', f'CUDA_PATH_V{cuda_version.replace(".", "_")}', 'PATH']
        for env_var in env_vars:
            current_value = os.environ.get(env_var, '')
            new_value = os.pathsep.join(paths_to_add + [current_value] if current_value else paths_to_add)
            os.environ[env_var] = new_value
            
        print('CUDA paths set up successfully')
        
    except Exception as e:
        print(f'Error setting up CUDA paths: {e}')
        print('Falling back to CPU mode')

def check_bundled_cuda():
    """Check for bundled CUDA in virtual environment."""
    venv_base = Path(sys.executable).parent.parent
    nvidia_base_path = venv_base / 'Lib' / 'site-packages' / 'nvidia'
    
    if not nvidia_base_path.exists():
        print('No CUDA installation found (neither system nor bundled), using CPU mode')
        return
        
    cuda_path = nvidia_base_path / 'cuda_runtime' / 'bin'
    cublas_path = nvidia_base_path / 'cublas' / 'bin'
    cudnn_path = nvidia_base_path / 'cudnn' / 'bin'
    
    if not all(p.exists() for p in [cuda_path, cublas_path, cudnn_path]):
        print('Some bundled CUDA components missing, using CPU mode')
        return
        
    paths_to_add = [str(cuda_path), str(cublas_path), str(cudnn_path)]
    print('Using bundled CUDA from virtual environment')
    
    env_vars = ['CUDA_PATH', 'CUDA_PATH_V12_4', 'PATH']
    for env_var in env_vars:
        current_value = os.environ.get(env_var, '')
        new_value = os.pathsep.join(paths_to_add + [current_value] if current_value else paths_to_add)
        os.environ[env_var] = new_value

# Set CUDA paths before anything else
set_cuda_paths()

# Single instance check via lock file
import tempfile
lockfile = os.path.join(tempfile.gettempdir(), 'whisperwriter.lock')

import msvcrt
try:
    lock_handle = open(lockfile, 'w')
    msvcrt.locking(lock_handle.fileno(), msvcrt.LK_NBLCK, 1)
except (IOError, OSError):
    print('WhisperWriter is already running. Exiting.')
    sys.exit(0)

print('Starting WhisperWriter...')
load_dotenv()
os.environ.setdefault('PYTHONUNBUFFERED', '1')
# Pass the (redirected) streams explicitly: under pythonw the child would
# otherwise inherit NULL handles and every traceback would be lost.
subprocess.run([sys.executable, os.path.join('src_python', 'main.py')],
               stdout=sys.stdout, stderr=sys.stderr)

# Release lock on exit
try:
    msvcrt.locking(lock_handle.fileno(), msvcrt.LK_UNLCK, 1)
    lock_handle.close()
except Exception:
    pass
