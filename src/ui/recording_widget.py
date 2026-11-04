from PyQt5.QtCore import Qt, QTimer, pyqtSignal
from PyQt5.QtGui import QFont
from PyQt5.QtWidgets import QApplication, QLabel, QHBoxLayout, QPushButton

from ui.base_window import BaseWindow


class RecordingWidget(BaseWindow):
    """
    Small always-on-top widget for the record-all thread: elapsed time,
    a LED that lights up when audio is actually being captured, and
    pause/stop buttons.
    """
    pauseClicked = pyqtSignal()
    stopClicked = pyqtSignal()

    def __init__(self):
        super().__init__('Recording', 250, 70)
        self.setWindowFlags(Qt.FramelessWindowHint | Qt.WindowStaysOnTopHint | Qt.Tool)
        self.initRecordingUI()

        self.led_timer = QTimer(self)
        self.led_timer.setSingleShot(True)
        self.led_timer.timeout.connect(lambda: self.set_led(False))

    def initRecordingUI(self):
        row = QHBoxLayout()
        row.setContentsMargins(4, 0, 4, 0)
        row.setSpacing(10)

        self.led_label = QLabel()
        self.led_label.setFixedSize(16, 16)
        self.set_led(False)

        self.time_label = QLabel('00:00')
        self.time_label.setFont(QFont('Segoe UI', 13, QFont.Bold))

        self.pause_button = self._make_button('⏸')
        self.pause_button.clicked.connect(self.pauseClicked.emit)

        self.stop_button = self._make_button('⏹')
        self.stop_button.clicked.connect(self.stopClicked.emit)

        row.addStretch(1)
        row.addWidget(self.led_label)
        row.addWidget(self.time_label)
        row.addStretch(1)
        row.addWidget(self.pause_button)
        row.addWidget(self.stop_button)

        self.main_layout.addLayout(row)

    def _make_button(self, text):
        button = QPushButton(text)
        button.setFont(QFont('Segoe UI', 12))
        button.setFixedSize(28, 28)
        button.setCursor(Qt.PointingHandCursor)
        button.setStyleSheet("""
            QPushButton {
                background-color: rgba(0, 0, 0, 25);
                border: none;
                border-radius: 14px;
                color: #404040;
                padding: 0px;
            }
            QPushButton:hover { background-color: rgba(0, 0, 0, 50); }
        """)
        return button

    def set_led(self, active):
        color = '#ff3040' if active else '#555555'
        self.led_label.setStyleSheet(
            f'background-color: {color}; border-radius: 8px;')

    def update_level(self, level, elapsed_seconds):
        """Called on every audio callback: LED reacts to real sound, timer updates.

        The thread boosts raw RMS 6x; 0.06 boosted = 0.01 raw — above room
        noise floor, below soft speech.
        """
        if level > 0.06:
            self.set_led(True)
            self.led_timer.start(200)
        minutes, seconds = divmod(int(elapsed_seconds), 60)
        self.time_label.setText(f'{minutes:02d}:{seconds:02d}')

    def set_paused(self, paused):
        self.pause_button.setText('▶' if paused else '⏸')

    def set_transcribing(self):
        """Recording done, transcription running: freeze the buttons and label."""
        self.pause_button.setEnabled(False)
        self.stop_button.setEnabled(False)
        self.led_timer.stop()
        self.set_led(False)
        self.time_label.setText('Transcribing…')

    def show(self):
        """Position the widget in the bottom-right corner of the screen."""
        screen = QApplication.primaryScreen().availableGeometry()
        self.move(screen.right() - self.width() - 20,
                  screen.bottom() - self.height() - 20)
        super().show()
