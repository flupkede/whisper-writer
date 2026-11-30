import torch  # Must be imported first before ctranslate2
import os
import sys
import time
from audioplayer import AudioPlayer
from pynput.keyboard import Controller, Key
from PyQt5.QtCore import QObject, QProcess, QTimer, pyqtSignal
from PyQt5.QtGui import QIcon
from PyQt5.QtWidgets import QApplication, QSystemTrayIcon, QMenu, QAction, QMessageBox, QLineEdit
import win32clipboard
import win32con

from key_listener import KeyListener
from result_thread import ResultThread
from ui.main_window import MainWindow
from ui.settings_window import SettingsWindow
from ui.status_window import StatusWindow
from ui.recording_widget import RecordingWidget
from transcription import create_local_model, has_resident_model, unload_local_model
from input_simulation import InputSimulator
from recorder_thread import RecorderThread
from utils import ConfigManager
from llm_processor import LLMProcessor
from debug_timing import t


class WhisperWriterApp(QObject):
    # Emitted from the key-listener thread; handled on the GUI thread,
    # because QWidget creation is only safe there.
    toggleRecordAllSignal = pyqtSignal()

    def __init__(self):
        """
        Initialize the application, opening settings window if no configuration file is found.
        """
        super().__init__()
        self.app = QApplication(sys.argv)
        self.app.setWindowIcon(QIcon(os.path.join('assets', 'ww-logo.png')))

        ConfigManager.initialize()

        self.settings_window = SettingsWindow()
        self.settings_window.settings_closed.connect(self.on_settings_closed)
        self.settings_window.settings_saved.connect(self.restart_app)

        if ConfigManager.config_file_exists():
            self.initialize_components()
            # Start listening immediately instead of showing main window
            self.key_listener.start()
        else:
            print('No valid configuration file found. Opening settings window...')
            self.settings_window.show()

    def initialize_components(self):
        """
        Initialize the components of the application.
        """
        self.input_simulator = InputSimulator()

        self.key_listener = KeyListener()
        self.key_listener.add_callback("on_activate", self.on_activation)
        self.key_listener.add_callback("on_activate_with_llm", self.on_activation_with_llm_cleanup)
        self.key_listener.add_callback("on_activate_with_llm_instruction", self.on_activation_with_llm_instruction)
        self.key_listener.add_callback("on_deactivate", self.on_deactivation)
        self.key_listener.add_callback("on_deactivate_with_llm", self.on_deactivation_with_llm)
        self.key_listener.add_callback("on_deactivate_with_llm_instruction", self.on_deactivation_with_llm_instruction)
        self.key_listener.add_callback("on_text_cleanup", self.handle_text_cleanup)
        self.key_listener.add_callback("on_toggle_record_all", self.toggleRecordAllSignal.emit)
        self.toggleRecordAllSignal.connect(self.on_toggle_record_all)

        model_options = ConfigManager.get_config_section('model_options')
        model_path = model_options.get('local', {}).get('model_path')
        self.local_model = create_local_model() if not model_options.get('use_api') else None
        self._last_model_use = time.time()
        if getattr(self, '_model_idle_timer', None) is None:
            idle_minutes = ConfigManager.get_config_value('model_options', 'local', 'idle_unload_minutes')
            if idle_minutes:
                self._model_idle_timer = QTimer(self)
                self._model_idle_timer.timeout.connect(self._maybe_unload_model)
                self._model_idle_timer.start(60_000)

        self.result_thread = None
        self.recorder_thread = None
        self.recording_widget = None
        self._retiring_recorders = []
        self.llm_processor = LLMProcessor() if ConfigManager.get_config_value('llm_post_processing', 'enabled') else None

        if not ConfigManager.get_config_value('misc', 'hide_status_window'):
            self.status_window = StatusWindow()

        self.create_tray_icon()

    def _maybe_unload_model(self):
        """Free VRAM when the model has been idle.

        On this 6 GB GPU the resident model pushes dwm into shared memory,
        which stalls desktop compositing (pointer stutter). The next
        transcription reloads the model transparently.
        """
        idle_minutes = ConfigManager.get_config_value('model_options', 'local', 'idle_unload_minutes')
        if not idle_minutes or not has_resident_model():
            return
        if self.result_thread and (self.result_thread.isRunning() or self.result_thread.is_transcribing):
            return
        if self.recorder_thread and self.recorder_thread.isRunning():
            return
        if time.time() - self._last_model_use < idle_minutes * 60:
            return
        ConfigManager.console_print(f'Whisper idle > {idle_minutes} min: unloading model to free VRAM.')
        if self.result_thread and not self.result_thread.isRunning():
            self.result_thread = None  # the finished thread still pins the model tuple
        self.local_model = None
        unload_local_model()

    def create_tray_icon(self):
        """
        Create the system tray icon and its context menu.
        """
        self.tray_icon = QSystemTrayIcon(QIcon(os.path.join('assets', 'ww-logo.png')), self.app)

        tray_menu = QMenu()

        record_all_action = QAction('Record mic + system audio (F6)', self.app)
        record_all_action.triggered.connect(self.on_toggle_record_all)
        tray_menu.addAction(record_all_action)

        voice_action = QAction('Voice to text (F9)', self.app)
        voice_action.triggered.connect(self.on_menu_voice_toggle)
        tray_menu.addAction(voice_action)

        tray_menu.addSeparator()

        settings_action = QAction('Settings', self.app)
        settings_action.triggered.connect(self.settings_window.show)
        tray_menu.addAction(settings_action)

        exit_action = QAction('Exit', self.app)
        exit_action.triggered.connect(self.exit_app)
        tray_menu.addAction(exit_action)

        self.tray_icon.setContextMenu(tray_menu)
        self.tray_icon.show()
        # Force tray icon to appear immediately
        from PyQt5.QtCore import QTimer
        QTimer.singleShot(500, lambda: self.tray_icon.showMessage('WhisperWriter', 'Ready', QSystemTrayIcon.Information, 1000))

    def cleanup(self):
        if self.key_listener:
            self.key_listener.stop()
        if self.recorder_thread and self.recorder_thread.isRunning():
            self.recorder_thread.stop()
        for thread in list(self._retiring_recorders):
            if thread.isRunning():
                thread.stop()
        self.close_recording_widget()
        if self.input_simulator:
            self.input_simulator.cleanup()

    def exit_app(self):
        """
        Exit the application.
        """
        self.cleanup()
        QApplication.quit()

    def restart_app(self):
        """Restart the application to apply the new settings."""
        self.cleanup()
        QApplication.quit()
        QProcess.startDetached(sys.executable, sys.argv)

    def on_settings_closed(self):
        """
        If settings is closed without saving on first run, initialize the components with default values.
        """
        if not os.path.exists(os.path.join('src', 'config.yaml')):
            QMessageBox.information(
                self.settings_window,
                'Using Default Values',
                'Settings closed without saving. Default values are being used.'
            )
            self.initialize_components()

    def on_activation(self, use_llm=False, is_instruction_mode=False):
        """
        Called when the activation key combination is pressed.
        Args:
            use_llm (bool): Whether to use LLM processing for this activation
            is_instruction_mode (bool): Whether to use instruction mode for LLM processing
        """
        t('F9 press -> on_activation')
        if self.result_thread and self.result_thread.isRunning():
            recording_mode = ConfigManager.get_config_value('recording_options', 'recording_mode')
            if recording_mode == 'press_to_toggle':
                self.result_thread.stop_recording()
            elif recording_mode == 'continuous':
                self.stop_result_thread()
            return

        # Refuse F9 while a record-all recording is active: the two audio
        # bindings (sounddevice / pyaudiowpatch) cannot share the process.
        if self.recorder_thread and self.recorder_thread.isRunning():
            self.tray_icon.showMessage('WhisperWriter',
                                       'Stop the mic+system recording (F6) first.',
                                       QSystemTrayIcon.Warning, 3000)
            return
        
        # If we get here, no thread is running, so start one
        self.use_llm = use_llm
        self.is_instruction_mode = is_instruction_mode
        self._last_model_use = time.time()
        self.start_result_thread()

    def on_activation_with_llm_cleanup(self):
        """Activation with LLM cleanup based on recording mode"""
        recording_mode = ConfigManager.get_config_value('recording_options', 'recording_mode')
        self.on_activation(use_llm=True, is_instruction_mode=False)

    def on_activation_with_llm_instruction(self):
        """Activation with LLM instruction processing based on recording mode"""
        recording_mode = ConfigManager.get_config_value('recording_options', 'recording_mode')
        """Activation with LLM instruction processing"""
        self.on_activation(use_llm=True, is_instruction_mode=True)

    def on_deactivation(self, use_llm=False, is_instruction_mode=False):
        """
        Called when the activation key combination is released.
        Args:
            use_llm (bool): Whether to use LLM processing for this deactivation
            is_instruction_mode (bool): Whether to use instruction mode for LLM processing
        """
        t('F9 release -> on_deactivation')
        self.use_llm = use_llm
        self.is_instruction_mode = is_instruction_mode
        
        ConfigManager.console_print(f"Deactivation called - use_llm: {use_llm}, is_instruction_mode: {is_instruction_mode}")
        ConfigManager.console_print(f"Recording mode: {ConfigManager.get_config_value('recording_options', 'recording_mode')}")
        ConfigManager.console_print(f"Result thread running: {self.result_thread and self.result_thread.isRunning()}")
        
        if ConfigManager.get_config_value('recording_options', 'recording_mode') == 'hold_to_record':
            if self.result_thread and self.result_thread.isRunning():
                ConfigManager.console_print("Stopping recording...")
                self.result_thread.stop_recording()

    def on_deactivation_with_llm(self):
        """Called when the LLM cleanup activation key combination is released."""
        ConfigManager.console_print("LLM cleanup deactivation triggered")
        self.on_deactivation(use_llm=True, is_instruction_mode=False)

    def on_deactivation_with_llm_instruction(self):
        """Called when the LLM instruction activation key combination is released."""
        ConfigManager.console_print("LLM instruction deactivation triggered")
        self.on_deactivation(use_llm=True, is_instruction_mode=True)

    def start_result_thread(self):
        """
        Start the result thread to record audio and transcribe it.
        """
        if self.result_thread and self.result_thread.isRunning():
            return

        self.result_thread = ResultThread(self.local_model, self.use_llm)
        if not ConfigManager.get_config_value('misc', 'hide_status_window'):
            self.result_thread.statusSignal.connect(self.status_window.updateStatus)
            self.status_window.closeSignal.connect(self.stop_result_thread)
        self.result_thread.resultSignal.connect(self.on_transcription_complete)
        self.result_thread.start()

    def stop_result_thread(self):
        """
        Stop the result thread.
        """
        if self.result_thread and self.result_thread.isRunning():
            self.result_thread.stop()

    def on_transcription_complete(self, result):
        """Process transcription with or without LLM based on activation type."""
        t('transcription complete -> GUI thread')
        self._last_model_use = time.time()
        try:
            if self.key_listener:
                self.key_listener.stop()

            recording_mode = ConfigManager.get_config_value('recording_options', 'recording_mode')
            if self.use_llm and self.llm_processor and recording_mode in ('press_to_toggle', 'hold_to_record', 'continuous', 'voice_activity_detection'):
                try:
                    if self.is_instruction_mode:
                        base_message = ConfigManager.get_config_value("llm_post_processing", "instruction_system_message")
                        file_path = ConfigManager.get_config_value("llm_post_processing", "instruction_system_message_file_path")
                        mode_name = "instruction"
                    else:
                        base_message = ConfigManager.get_config_value("llm_post_processing", "system_prompt")
                        file_path = ConfigManager.get_config_value("llm_post_processing", "system_prompt_file_path")
                        mode_name = "cleanup"
                    
                    system_message = base_message.strip() if base_message else ""
                    ConfigManager.console_print(f"Retrieved {mode_name} base message from settings: {system_message}")
                    
                    if file_path and os.path.exists(file_path):
                        try:
                            with open(file_path, 'r', encoding='utf-8') as file:
                                file_content = file.read().strip()
                                if file_content:
                                    if system_message:
                                        system_message = f"{system_message}\n\n{file_content}"
                                    else:
                                        system_message = file_content
                        except Exception as e:
                            ConfigManager.console_print(f"Error reading system message file: {str(e)}")
                    
                    if not system_message:
                        ConfigManager.console_print("Warning: No system message found, using original transcription")
                        return result
                    
                    t('llm_start')
                    processed_result = self.llm_processor.process_text(result, system_message)
                    if processed_result:
                        result = processed_result.strip()
                    else:
                        ConfigManager.console_print("LLM processing failed, using original transcription")
                    t('llm_end')
                    
                except Exception as e:
                    ConfigManager.console_print(f"Error processing text through LLM: {str(e)}")
                    return result

            t('typing_start')
            self.input_simulator.typewrite(result)
            t('typing_end')
            
            if ConfigManager.get_config_value('misc', 'noise_on_completion'):
                AudioPlayer(os.path.join('assets', 'beep.wav')).play(block=True)

            if ConfigManager.get_config_value('recording_options', 'recording_mode') == 'continuous':
                self.start_result_thread()

        finally:
            if self.key_listener:
                self.key_listener.start()

    def on_menu_voice_toggle(self):
        """
        Menu equivalent of the F9 activation: start recording, or stop the
        running one regardless of recording mode (menu clicks have no key
        release, so hold_to_record would otherwise never stop).
        """
        if self.result_thread and self.result_thread.isRunning():
            self.result_thread.stop_recording()
            return
        self.on_activation()

    def on_toggle_record_all(self):
        """
        Toggle the record-all thread (microphone + system audio via WASAPI loopback).
        """
        # F9 uses the sounddevice PortAudio instance; running both bindings at
        # once is unsupported (see recorder_thread.py), so refuse politely.
        if self.result_thread and self.result_thread.isRunning():
            self.tray_icon.showMessage('WhisperWriter',
                                       'Stop the voice recording (F9) first.',
                                       QSystemTrayIcon.Warning, 3000)
            return

        if self.recorder_thread and self.recorder_thread.isRunning():
            # Park the stopping thread so it can finish saving without being
            # garbage-collected mid-run, then stop (do NOT start a new one).
            retiring = self.recorder_thread
            retiring.stop_recording()
            retiring.finished.connect(lambda t=retiring: self._retiring_recorders.remove(t))
            self._retiring_recorders.append(retiring)
            return

        self.recorder_thread = RecorderThread(self.local_model)
        self._last_model_use = time.time()
        self.recorder_thread.statusSignal.connect(self.on_recorder_status)
        self.recorder_thread.levelSignal.connect(self.on_recorder_level)
        self.recorder_thread.start()
        self.set_recording_indicator(True)

        self.recording_widget = RecordingWidget()
        self.recording_widget.pauseClicked.connect(self.on_recorder_pause)
        self.recording_widget.stopClicked.connect(self.recorder_thread.stop_recording)
        self.recording_widget.show()

    def on_recorder_pause(self):
        """Toggle pause on the active record-all thread and update the widget."""
        if self.recorder_thread and self.recorder_thread.isRunning():
            self.recorder_thread.toggle_pause()
            self.recording_widget.set_paused(self.recorder_thread.paused)

    def on_recorder_level(self, level, elapsed_seconds):
        """Feed audio level and elapsed time to the recording widget."""
        # Ignore signals from a retired thread so it cannot feed the new widget.
        if self.sender() is not self.recorder_thread:
            return
        if self.recording_widget:
            self.recording_widget.update_level(level, elapsed_seconds)

    def close_recording_widget(self):
        if self.recording_widget:
            self.recording_widget.close()
            self.recording_widget = None

    def set_recording_indicator(self, active):
        """Persistent tray indicator while the record-all recording is running."""
        if active:
            self.tray_icon.setIcon(QIcon(os.path.join('assets', 'recording-red.png')))
            self.tray_icon.setToolTip('Recording mic + system audio... Press F6 to stop')
        else:
            self.tray_icon.setIcon(QIcon(os.path.join('assets', 'ww-logo.png')))
            self.tray_icon.setToolTip('WhisperWriter')

    def on_recorder_status(self, message, is_error):
        """Show tray notifications for the record-all thread."""
        # Ignore signals from a retired thread so it cannot clear the
        # indicator of the thread that is actually recording.
        if self.sender() is not self.recorder_thread:
            return
        if message == 'recording_all_started':
            text = 'Recording microphone + system audio started. Press F6 again to stop.'
        elif message == 'recording_all_transcribing':
            if self.recording_widget:
                self.recording_widget.set_transcribing()
            return
        elif message == 'recording_all_stopped':
            self.set_recording_indicator(False)
            self.close_recording_widget()
            return
        elif message.startswith('recording_all_saved:'):
            # Recording phase done; keep the widget open during transcription.
            self.set_recording_indicator(False)
            return
        elif message.startswith('recording_all_done:'):
            transcript_path, _, synthesis = message.split(':', 1)[1].partition('|')
            text = f'Transcript: {transcript_path}\nSynthesis: {synthesis}'
            self.set_recording_indicator(False)
            self.close_recording_widget()
        elif message.startswith('recording_all_synthesis_failed:'):
            text = f'Transcript saved, synthesis failed: {message.split(":", 1)[1]}'
            self.set_recording_indicator(False)
            self.close_recording_widget()
        elif message.startswith('recording_all_error:'):
            text = f'Recording failed: {message.split(":", 1)[1]}'
            self.set_recording_indicator(False)
            self.close_recording_widget()
        else:
            return
        self.tray_icon.showMessage('WhisperWriter', text,
                                   QSystemTrayIcon.Critical if is_error else QSystemTrayIcon.Information,
                                   3000)

    def handle_text_cleanup(self):
        """Handle the text selection cleanup shortcut."""
        if not self.llm_processor:
            return
        
        saved_formats = {}
        win32clipboard.OpenClipboard()
        
        try:
            format_id = win32clipboard.EnumClipboardFormats(0)
            while format_id:
                try:
                    data = win32clipboard.GetClipboardData(format_id)
                    saved_formats[format_id] = data
                except:
                    pass
                format_id = win32clipboard.EnumClipboardFormats(format_id)
            
            clipboard_text = saved_formats.get(win32con.CF_UNICODETEXT)
            win32clipboard.CloseClipboard()

            if not clipboard_text:
                ConfigManager.console_print("No text in clipboard")
                return
            
            base_message = ConfigManager.get_config_value("llm_post_processing", "text_cleanup_system_message")
            file_path = ConfigManager.get_config_value("llm_post_processing", "text_cleanup_system_message_file_path")
            system_message = base_message.strip() if base_message else ""
            
            if file_path and os.path.exists(file_path):
                try:
                    with open(file_path, 'r', encoding='utf-8') as file:
                        file_content = file.read().strip()
                        if file_content:
                            if system_message:
                                system_message = f"{system_message}\n\n{file_content}"
                            else:
                                system_message = file_content
                except Exception as e:
                    ConfigManager.console_print(f"Error reading cleanup system message file: {str(e)}")
            
            if not system_message:
                return
            
            cleaned_text = self.llm_processor.process_text(clipboard_text, system_message)
            
            if cleaned_text and cleaned_text != clipboard_text:
                try:
                    keyboard = Controller()
                    win32clipboard.OpenClipboard()
                    win32clipboard.EmptyClipboard()
                    win32clipboard.SetClipboardText(cleaned_text)
                    win32clipboard.CloseClipboard()
                    
                    try:
                        keyboard.press(Key.delete)
                        keyboard.release(Key.delete)
                        time.sleep(0.1)
                        
                        with keyboard.pressed(Key.ctrl):
                            keyboard.press('v')
                            keyboard.release('v')
                        
                        if ConfigManager.get_config_value('misc', 'noise_on_completion'):
                            AudioPlayer(os.path.join('assets', 'beep.wav')).play(block=True)
                            
                    finally:
                        keyboard.release(Key.ctrl)
                        keyboard.release('v')
                        keyboard.release(Key.delete)
                        
                        time.sleep(0.1)
                        win32clipboard.OpenClipboard()
                        win32clipboard.EmptyClipboard()
                        for format_id, data in saved_formats.items():
                            try:
                                win32clipboard.SetClipboardData(format_id, data)
                            except:
                                pass
                        win32clipboard.CloseClipboard()
                        
                    self.key_listener.text_cleanup_chord.pressed_keys.clear()
                    
                except Exception as e:
                    ConfigManager.console_print(f"Error simulating keyboard: {str(e)}")
            
        except Exception as e:
            ConfigManager.console_print(f"Error cleaning text: {str(e)}")
        finally:
            try:
                win32clipboard.CloseClipboard()
            except:
                pass
            self.key_listener.start()

    def run(self):
        """
        Start the application.
        """
        sys.exit(self.app.exec_())


if __name__ == '__main__':
    app = WhisperWriterApp()
    app.run()
