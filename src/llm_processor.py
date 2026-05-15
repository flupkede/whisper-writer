import os
import json
import requests
from utils import ConfigManager
from keyring_manager import KeyringManager
from openai import OpenAI
from anthropic import Anthropic
import google.genai as genai
import importlib
import ollama
from groq import Groq

# Check if Ollama is available
HAS_OLLAMA = importlib.util.find_spec("ollama") is not None
