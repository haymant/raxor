-- Direct LLM profiles (docs/LLM-PROVIDERS.md): a profile executes
-- via a standalone OpenAI-compatible HTTP server (oMLX / MLX-LM /
-- Ollama / LM Studio / OpenAI / generic) when
-- executor_kind='llm'. No embedded GGUF/llama.cpp. The API key is
-- never stored: llm_api_key_secret_ref names a server environment
-- variable (`env:NAME` or bare `NAME`), resolved at call time.
ALTER TABLE profiles ADD COLUMN IF NOT EXISTS llm_preset TEXT;
ALTER TABLE profiles ADD COLUMN IF NOT EXISTS llm_base_url TEXT;
ALTER TABLE profiles ADD COLUMN IF NOT EXISTS llm_model TEXT;
ALTER TABLE profiles ADD COLUMN IF NOT EXISTS llm_api_key_secret_ref TEXT;
ALTER TABLE profiles ADD COLUMN IF NOT EXISTS llm_temperature DOUBLE PRECISION;
ALTER TABLE profiles ADD COLUMN IF NOT EXISTS llm_max_tokens INTEGER;
