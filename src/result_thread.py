import os
import time
import traceback
import numpy as np
import sounddevice as sd
import tempfile
import wave
import webrtcvad
from PyQt5.QtCore import QThread, QMutex, pyqtSignal
from collections import deque
from threading import Event

from transcription import transcribe
from debug_timing import t
from utils import ConfigManager
from media_controller import MediaController


class ResultThread(QThread):
    statusSignal = pyqtSignal(str, bool)
    resultSignal = pyqtSignal(str)

    def __init__(self, local_model=None, use_llm=False):
        super().__init__()
        self.local_model = local_model
        self.use_llm = use_llm
        self.is_recording = False
        self.is_running = True
        self.sample_rate = None
        self.mutex = QMutex()
        self.stop_event = Event()
        self.media_controller = MediaController()
        self.last_audio_time = time.time()
        self.is_transcribing = False

    def stop_recording(self):
        self.mutex.lock()
        self.is_recording = False
        self.mutex.unlock()

    def stop(self):
        self.mutex.lock()
        self.is_running = False
        self.mutex.unlock()
        self.statusSignal.emit('idle', False)
        self.wait()

    def run(self):
        try:
            if not self.is_running:
                return

            if ConfigManager.get_config_value('misc', 'pause_media_during_recording'):
                self.media_controller.pause_media()
                self.media_controller.was_playing = True

            self.mutex.lock()
            self.is_recording = True
            self.mutex.unlock()

            ConfigManager.console_print('Recording...')
            debug_audio = os.environ.get('WW_DEBUG_AUDIO')
            if debug_audio:
                import soundfile as sf
                audio_data, _ = sf.read(debug_audio, dtype='int16')
                t(f'debug audio injected: {debug_audio}')
            else:
                audio_data = self._record_audio()
            # UI update happens inside _record_audio after stream is ready

            if not self.is_running:
                return

            if audio_data is None or len(audio_data) == 0:
                self.statusSignal.emit('idle', self.use_llm)
                return

            self.is_transcribing = True
            self.statusSignal.emit('transcribing', self.use_llm)
            ConfigManager.console_print('Transcribing...')

            t(f'audio ready: {len(audio_data)} samples')
            t('transcribe_start')
            start_time = time.time()
            result = transcribe(audio_data, self.local_model)
            end_time = time.time()
            t('transcribe_end')

            transcription_time = end_time - start_time
            ConfigManager.console_print(f'Transcription completed in {transcription_time:.2f} seconds. Post-processed line: {result}')

            if not self.is_running:
                return

            self.statusSignal.emit('idle', self.use_llm)
            t('result emitted -> GUI thread')
            self.resultSignal.emit(result)

            self.is_transcribing = False
            self.last_audio_time = time.time()

            if ConfigManager.get_config_value('misc', 'pause_media_during_recording'):
                self.media_controller.resume_media()

        except Exception as e:
            ConfigManager.console_print(f"Error in ResultThread: {str(e)}")
            traceback.print_exc()
            self.statusSignal.emit('error', self.use_llm)
            self.resultSignal.emit('')
        finally:
            self.is_transcribing = False
            self.local_model = None  # drop the model pin so an idle unload can free VRAM

    def _record_audio(self):
        recording_options = ConfigManager.get_config_section('recording_options')
        self.sample_rate = recording_options.get('sample_rate') or 16000
        frame_duration_ms = 30
        frame_size = int(self.sample_rate * (frame_duration_ms / 1000.0))
        silence_duration_ms = recording_options.get('silence_duration') or 900
        silence_frames = int(silence_duration_ms / frame_duration_ms)
        continuous_timeout = ConfigManager.get_config_value('recording_options', 'continuous_timeout')
        recording_mode = recording_options.get('recording_mode') or 'continuous'

        initial_frames_to_skip = 0  # No initial frames to skip

        vad = None
        if recording_mode in ('voice_activity_detection', 'continuous'):
            vad = webrtcvad.Vad(2)
            speech_detected = False
            silent_frame_count = 0

        # Pre-roll buffer: keeps last 0.5s of audio before recording starts
        preroll_frames = int(0.5 * self.sample_rate)
        preroll_buffer = deque(maxlen=preroll_frames)
        audio_buffer = deque(maxlen=frame_size)
        recording = []
        last_speech_time = time.time()
        data_ready = Event()

        stream_started = Event()

        def audio_callback(indata, frames, time, status):
            if status:
                ConfigManager.console_print(f"Audio callback status: {status}")
            audio_buffer.extend(indata[:, 0])
            preroll_buffer.extend(indata[:, 0])
            if not stream_started.is_set():
                stream_started.set()  # Signal that stream is ready
                self.statusSignal.emit('recording', self.use_llm)  # Now update UI
            data_ready.set()

        blocksize = recording_options.get('blocksize') or frame_size
        with sd.InputStream(samplerate=self.sample_rate, channels=1, dtype='int16',
                            blocksize=blocksize, device=recording_options.get('sound_device'),
                            callback=audio_callback):
            # Prepend pre-roll audio so we don't miss the start
            recording.extend(list(preroll_buffer))
            while self.is_running and self.is_recording:
                data_ready.wait()
                data_ready.clear()

                if len(audio_buffer) < frame_size:
                    continue

                frame = np.array(list(audio_buffer), dtype=np.int16)
                audio_buffer.clear()
                recording.extend(frame)

                if initial_frames_to_skip > 0:
                    initial_frames_to_skip -= 1
                    continue

                if recording_mode == 'voice_activity_detection' or recording_mode == 'continuous':
                    if vad and vad.is_speech(frame.tobytes(), self.sample_rate):
                        last_speech_time = time.time()
                        if recording_mode == 'continuous':
                            silent_frame_count = 0
                        if not speech_detected:
                            ConfigManager.console_print("Speech detected.")
                            speech_detected = True
                    else:
                        if recording_mode == 'continuous':  
                            silent_frame_count += 1

                if (recording_mode == 'continuous' and 
                    continuous_timeout > 0 and 
                    time.time() - last_speech_time > continuous_timeout):
                    ConfigManager.console_print(f"[DEBUG] No audio detected for {continuous_timeout} seconds. Stopping continuous recording.")
                    self.is_running = False
                    self.is_recording = False
                    self.statusSignal.emit('idle', False)
                    return None

                if recording_mode == 'voice_activity_detection' or recording_mode == 'continuous':
                    if speech_detected and silent_frame_count > silence_frames:
                        break

        audio_data = np.array(recording, dtype=np.int16)
        duration = len(audio_data) / self.sample_rate

        ConfigManager.console_print(f'Recording finished. Size: {audio_data.size} samples, Duration: {duration:.2f} seconds')

        min_duration_ms = recording_options.get('min_duration') or 100
        if (duration * 1000) < min_duration_ms:
            ConfigManager.console_print(f'Discarded due to being too short.')
            return None

        return audio_data
