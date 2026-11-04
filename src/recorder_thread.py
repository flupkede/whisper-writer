import os
import time
import wave
import traceback
import numpy as np
import sounddevice as sd
from PyQt5.QtCore import QThread, QMutex, pyqtSignal

from utils import ConfigManager


class RecorderThread(QThread):
    """
    Records microphone and system audio (WASAPI loopback) simultaneously
    and saves the mix as a WAV file in ~/Recordings.
    """
    statusSignal = pyqtSignal(str, bool)  # (message, is_error)
    levelSignal = pyqtSignal(float, float)  # (audio level 0..1, elapsed seconds)

    def __init__(self):
        super().__init__()
        self.mutex = QMutex()
        self.is_recording = False
        self.is_running = True
        self.stop_requested = False
        self.paused = False
        self.recorded_frames = 0
        self.sample_rate = 48000

    def toggle_pause(self):
        self.mutex.lock()
        self.paused = not self.paused
        self.mutex.unlock()

    def stop_recording(self):
        self.mutex.lock()
        self.is_recording = False
        self.stop_requested = True
        self.mutex.unlock()

    def stop(self):
        self.mutex.lock()
        self.is_running = False
        self.mutex.unlock()
        self.wait()

    def _find_loopback_device(self):
        """Find the default output device under the WASAPI host API."""
        wasapi_index = None
        for i, hostapi in enumerate(sd.query_hostapis()):
            if 'WASAPI' in hostapi['name']:
                wasapi_index = i
                break
        if wasapi_index is None:
            raise RuntimeError('No WASAPI host API found; loopback recording is only supported on Windows with WASAPI.')
        default_output = sd.query_hostapis(wasapi_index)['default_output_device']
        if default_output is None or default_output < 0:
            raise RuntimeError('No default output device found for loopback recording.')
        return default_output

    def run(self):
        try:
            loopback_device = self._find_loopback_device()
            mic_device = ConfigManager.get_config_value('recording_options', 'sound_device')

            recordings_dir = os.path.join(os.path.expanduser('~'), 'Recordings')
            os.makedirs(recordings_dir, exist_ok=True)
            file_path = os.path.join(recordings_dir, f'recording_{time.strftime("%Y%m%d_%H%M%S")}.wav')

            loopback_blocks = []
            mic_blocks = []
            wasapi_settings = sd.WasapiSettings(loopback=True)

            def loopback_callback(indata, frames, time_info, status):
                if status:
                    ConfigManager.console_print(f'Loopback status: {status}')
                self._handle_audio(indata, loopback_blocks, count_frames=False)

            def mic_callback(indata, frames, time_info, status):
                if status:
                    ConfigManager.console_print(f'Mic status: {status}')
                self._handle_audio(indata, mic_blocks, count_frames=True)

            self.mutex.lock()
            if self.stop_requested:
                # Stop was pressed before the streams started; nothing to record.
                self.mutex.unlock()
                self.statusSignal.emit('recording_all_stopped', False)
                return
            self.is_recording = True
            self.mutex.unlock()
            self.statusSignal.emit('recording_all_started', False)

            with sd.InputStream(samplerate=self.sample_rate, channels=2, dtype='int16',
                                device=loopback_device, extra_settings=wasapi_settings,
                                callback=loopback_callback), \
                 sd.InputStream(samplerate=self.sample_rate, channels=1, dtype='int16',
                                device=mic_device, callback=mic_callback):
                while self.is_running and self.is_recording:
                    time.sleep(0.1)

            self._save_mix(loopback_blocks, mic_blocks, file_path)
            self.statusSignal.emit(f'recording_all_saved:{file_path}', False)

        except Exception as e:
            ConfigManager.console_print(f'Error in RecorderThread: {str(e)}')
            traceback.print_exc()
            self.statusSignal.emit(f'recording_all_error:{str(e)}', True)

    def _handle_audio(self, indata, blocks, count_frames=False):
        """Buffer audio unless paused; emit level + elapsed time for the widget.

        Only one stream counts frames (the mic), mirroring how _save_mix
        derives duration from the longest stream — counting both would
        double the elapsed time.
        """
        self.mutex.lock()
        paused = self.paused
        if not paused:
            blocks.append(indata.copy())
            if count_frames:
                self.recorded_frames += len(indata)
        self.mutex.unlock()
        rms = float(np.sqrt(np.mean(indata.astype(np.float64) ** 2))) / 32768.0
        self.levelSignal.emit(rms if not paused else 0.0, self.recorded_frames / self.sample_rate)

    def _save_mix(self, loopback_blocks, mic_blocks, file_path):
        """Mix loopback (stereo) and mic (mono) into one stereo WAV file."""
        loopback = np.concatenate(loopback_blocks) if loopback_blocks else np.empty((0, 2), dtype=np.int16)
        mic = np.concatenate(mic_blocks) if mic_blocks else np.empty((0, 1), dtype=np.int16)

        frames = max(len(loopback), len(mic))
        if frames == 0:
            ConfigManager.console_print('RecorderThread: nothing recorded, skipping file.')
            return

        loopback_padded = np.zeros((frames, 2), dtype=np.int32)
        loopback_padded[:len(loopback)] = loopback
        mic_padded = np.zeros((frames, 2), dtype=np.int32)
        mic_padded[:len(mic), 0] = mic[:, 0]
        mic_padded[:len(mic), 1] = mic[:, 0]

        mix = loopback_padded + mic_padded
        mix = np.clip(mix, -32768, 32767).astype(np.int16)

        with wave.open(file_path, 'wb') as wf:
            wf.setnchannels(2)
            wf.setsampwidth(2)
            wf.setframerate(self.sample_rate)
            wf.writeframes(mix.tobytes())

        duration = frames / self.sample_rate
        ConfigManager.console_print(f'RecorderThread: saved {file_path} ({duration:.1f}s)')
