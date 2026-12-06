-- v7 (#269): 镜头解读表可选存储内置确定性排盘结构 JSON（ChartData）与解读来源标记（offline_llm | local_engine）。
ALTER TABLE readings ADD COLUMN chart_data_json TEXT;
ALTER TABLE readings ADD COLUMN interpretation_mode TEXT;
