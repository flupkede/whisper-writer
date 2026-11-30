import os
import time
import wave
import traceback
import subprocess
import numpy as np
import sounddevice as sd
import soundfile as sf
import torch
import torchaudio
import pyaudiowpatch as pa
from PyQt5.QtCore import QThread, QMutex, pyqtSignal

from transcription import transcribe
from utils import ConfigManager

CLAUDE_SYNTHESIS_MODEL = 'haiku'
CLAUDE_SYNTHESIS_TIMEOUT_S = 300
SYNTHESIS_PROMPT = (
    'The text below is a transcript of a recorded conversation or audio. '
    'Write a concise synthesis: main points, decisions and action items. '
    'Answer in the language of the transcript.\n\nTranscript:\n'
)


class RecorderThread(QThread):
    """
    Records microphone and system audio (WASAPI loopback) simultaneously
    and saves the mix as a WAV file in ~/Recordings.
    """
    statusSignal = pyqtSignal(str, bool)  # (message, is_error)
    levelSignal = pyqtSignal(float, float)  # (audio level 0..1, elapsed seconds)

    def __init__(self, local_model=None):
        super().__init__()
        self.local_model = local_model
        self.mutex = QMutex()
        self.is_recording = False
        self.is_running = True
        self.stop_requested = False
        self.paused = False
        self.recorded_frames = 0
        self._last_level_emit = 0.0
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

    def _find_loopback_device(self, pyaudio):
        """Find the default WASAPI loopback device (mirrors the default output)."""
        try:
            return pyaudio.get_default_wasapi_loopback()
        except OSError as e:
            raise RuntimeError(f'No WASAPI loopback device found: {e}')

    def _find_mic_device(self, pyaudio):
        """Map the configured sounddevice index to a pyaudio input device by name."""
        mic_device = ConfigManager.get_config_value('recording_options', 'sound_device')
        if mic_device is not None:
            try:
                mic_name = sd.query_devices(int(mic_device))['name'].strip()
                for i in range(pyaudio.get_device_count()):
                    info = pyaudio.get_device_info_by_index(i)
                    if info['maxInputChannels'] > 0 and info['name'].strip() == mic_name:
                        return i
                ConfigManager.console_print(f'RecorderThread: mic device {mic_device} ({mic_name}) not found in pyaudio, using default input.')
            except (ValueError, TypeError):
                pass
        return None  # None = PortAudio default input

    def run(self):
        pyaudio = None
        try:
            pyaudio = pa.PyAudio()
            loopback_device = self._find_loopback_device(pyaudio)
            loopback_rate = int(loopback_device['defaultSampleRate'])
            self.sample_rate = loopback_rate
            mic_index = self._find_mic_device(pyaudio)

            recordings_dir = os.path.join(os.path.expanduser('~'), 'Recordings')
            os.makedirs(recordings_dir, exist_ok=True)
            file_path = os.path.join(recordings_dir, f'recording_{time.strftime("%Y%m%d_%H%M%S")}.wav')

            loopback_blocks = []
            mic_blocks = []

            self.mutex.lock()
            if self.stop_requested:
                # Stop was pressed before the streams started; nothing to record.
                self.mutex.unlock()
                self.statusSignal.emit('recording_all_stopped', False)
                return
            self.is_recording = True
            self.mutex.unlock()
            self.statusSignal.emit('recording_all_started', False)

            # Blocking-mode streams: pyaudiowpatch callback streams crash on
            # Python 3.14 when a second stream is opened, and sounddevice
            # cannot coexist with pyaudio in one process (two PortAudio
            # instances). The thread reads both streams itself.
            loopback_stream = pyaudio.open(
                format=pa.paInt16,
                channels=2,
                rate=loopback_rate,
                input=True,
                input_device_index=loopback_device['index'],
                frames_per_buffer=1024,
            )
            mic_stream = pyaudio.open(
                format=pa.paInt16,
                channels=1,
                rate=loopback_rate,
                input=True,
                input_device_index=mic_index,
                frames_per_buffer=1024,
            )
            try:
                while self.is_running and self.is_recording:
                    loopback_data = loopback_stream.read(1024, exception_on_overflow=False)
                    mic_data = mic_stream.read(1024, exception_on_overflow=False)
                    rms_loopback = self._buffer_audio(
                        np.frombuffer(loopback_data, dtype=np.int16).reshape(-1, 2),
                        loopback_blocks, count_frames=False)
                    rms_mic = self._buffer_audio(
                        np.frombuffer(mic_data, dtype=np.int16),
                        mic_blocks, count_frames=True)
                    self._emit_level(max(rms_loopback, rms_mic))
            finally:
                loopback_stream.stop_stream()
                loopback_stream.close()
                mic_stream.stop_stream()
                mic_stream.close()

            wrote_file = self._save_mix(loopback_blocks, mic_blocks, file_path)
            if not wrote_file:
                self.statusSignal.emit('recording_all_stopped', False)
                return

            self.statusSignal.emit(f'recording_all_saved:{file_path}', False)
            self._transcribe_and_synthesize(file_path)

        except Exception as e:
            ConfigManager.console_print(f'Error in RecorderThread: {str(e)}')
            traceback.print_exc()
            self.statusSignal.emit(f'recording_all_error:{str(e)}', True)
        finally:
            self.local_model = None  # drop the model pin so an idle unload can free VRAM
            if pyaudio:
                pyaudio.terminate()

    def _buffer_audio(self, indata, blocks, count_frames=False):
        """Buffer audio unless paused; return its RMS level (0..1)."""
        self.mutex.lock()
        paused = self.paused
        if not paused:
            blocks.append(indata.copy())
            if count_frames:
                self.recorded_frames += len(indata)
        self.mutex.unlock()
        return float(np.sqrt(np.mean(indata.astype(np.float64) ** 2))) / 32768.0

    def _emit_level(self, rms):
        """Emit the combined level with a perceptual boost, throttled to 20/s."""
        now = time.time()
        if now - self._last_level_emit >= 0.05:
            self._last_level_emit = now
            self.mutex.lock()
            elapsed = self.recorded_frames / self.sample_rate
            paused = self.paused
            self.mutex.unlock()
            self.levelSignal.emit(min(1.0, rms * 6) if not paused else 0.0, elapsed)

    def _save_mix(self, loopback_blocks, mic_blocks, file_path):
        """Mix loopback (stereo) and mic (mono) into one stereo WAV file.

        Returns False when there was nothing to write (zero frames).
        """
        loopback = np.concatenate(loopback_blocks) if loopback_blocks else np.empty((0, 2), dtype=np.int16)
        mic = np.concatenate(mic_blocks) if mic_blocks else np.empty((0, 1), dtype=np.int16)
        mic = mic.reshape(-1, 1)

        frames = max(len(loopback), len(mic))
        if frames == 0:
            ConfigManager.console_print('RecorderThread: nothing recorded, skipping file.')
            return False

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
        return True

    def _transcribe_and_synthesize(self, wav_path):
        """Transcribe the saved WAV and write transcript + claude synthesis next to it."""
        try:
            self.statusSignal.emit('recording_all_transcribing', False)

            target_rate = ConfigManager.get_config_section('recording_options').get('sample_rate') or 16000
            data, rate = sf.read(wav_path, dtype='int16')
            mono = torch.from_numpy(data.astype(np.float32)).mean(dim=1)
            if rate != target_rate:
                mono = torchaudio.functional.resample(mono, rate, target_rate)
            audio_16k = mono.clamp_(-32768, 32767).to(torch.int16).numpy()

            transcript = transcribe(audio_16k, self.local_model)

            base, _ = os.path.splitext(wav_path)
            transcript_path = base + '.txt'
            with open(transcript_path, 'w', encoding='utf-8') as f:
                f.write(transcript)
            ConfigManager.console_print(f'RecorderThread: transcript written to {transcript_path}')

            if not transcript.strip():
                self.statusSignal.emit(f'recording_all_done:{transcript_path}|no speech detected', False)
                return

            synthesis_path = base + '_synthesis.md'
            synthesis = self._claude_synthesis(transcript)
            with open(synthesis_path, 'w', encoding='utf-8') as f:
                f.write(synthesis)
            ConfigManager.console_print(f'RecorderThread: synthesis written to {synthesis_path}')

            self.statusSignal.emit(f'recording_all_done:{transcript_path}|{synthesis_path}', False)

        except FileNotFoundError:
            ConfigManager.console_print('RecorderThread: claude CLI not found; transcript saved without synthesis.')
            self.statusSignal.emit('recording_all_synthesis_failed:claude CLI not found', False)
        except Exception as e:
            ConfigManager.console_print(f'RecorderThread: transcribe/synthesize error: {e}')
            traceback.print_exc()
            self.statusSignal.emit(f'recording_all_synthesis_failed:{e}', True)

    def _claude_synthesis(self, transcript):
        """Ask the claude CLI (print mode) for a synthesis of the transcript."""
        result = subprocess.run(
            ['claude', '-p', '--model', CLAUDE_SYNTHESIS_MODEL],
            input=SYNTHESIS_PROMPT + transcript,
            capture_output=True, text=True, encoding='utf-8',
            timeout=CLAUDE_SYNTHESIS_TIMEOUT_S, shell=True,
        )
        if result.returncode != 0:
            raise RuntimeError(f'claude exit {result.returncode}: {result.stderr.strip()[:200]}')
        return result.stdout
