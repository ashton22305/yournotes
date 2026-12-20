# The model is baked in because the container has no route out.
FROM ghcr.io/ggml-org/llama.cpp:server
ADD https://huggingface.co/nomic-ai/nomic-embed-text-v1.5-GGUF/resolve/main/nomic-embed-text-v1.5.Q8_0.gguf /models/embed.gguf
RUN chmod 644 /models/embed.gguf
USER 10001:10001
CMD ["-m", "/models/embed.gguf", "--embeddings", "--host", "0.0.0.0", "--port", "8080", "-c", "8192", "-b", "2048", "-ub", "2048", "-np", "4"]
