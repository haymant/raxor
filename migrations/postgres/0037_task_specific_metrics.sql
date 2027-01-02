-- Task-specific quality metrics (quote precision, coherence,
-- TTS pace/F0/timbre/CER, ASR WER, readability, video QA,
-- publish, user rating, context fit, switches, load).
ALTER TABLE task_metrics ADD COLUMN task_specific_json TEXT;
