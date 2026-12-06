---
title: Models and keys
order: 40
summary: Choose how Takeaway transcribes and summarises, with an on-device model, your own provider key, or a Takeaway account.
---

## Three ways to run Takeaway

Takeaway needs one model to transcribe speech and one to write summaries. You can use a model on your Mac, a provider you hold a key for, or a Takeaway account.

## Where the settings live

Open **Settings**. **Transcription** sets the speech model. **Intelligence** sets the model that writes summaries.

**Model being used** shows the active provider and model. **Configure providers** lists the providers you can set up.

## Download an on-device model

On-device transcription keeps audio on your Mac. Soniqo requires Apple Silicon. Apple Speech requires macOS 26 or later.

1. Open **Settings** and choose **Transcription**.
2. Select **Manage local models**.
3. Select **Download** beside a model and wait until the row reads Downloaded.
4. Select **Use** on that row.

Select **Delete** on the same row to remove a model.

For summaries on your Mac, choose Apple Intelligence, Ollama or LM Studio in **Intelligence**. None of them needs a key. On-device models can take a few minutes to warm up before summary text appears.

## Add a provider key

1. Open **Settings** and choose **Transcription** or **Intelligence**.
2. Under **Configure providers**, find the provider and select its card.
3. Fill in **API key**. Most cards also show a **Base URL**.
4. Press Return to save. The key is kept in the system keyring.
5. Under **Model being used**, pick the provider, then pick a model.

## Providers in the list

In **Transcription**, **Configure providers** lists Deepgram, AssemblyAI, OpenAI, OpenRouter, Alibaba Cloud Model Studio, Z.AI, SiliconFlow, Google Gemini, Google Cloud Speech-to-Text, Amazon Transcribe, Azure AI Speech, ElevenLabs, Soniox, Meta Muse, Speechmatics, Groq, Mistral, Rev AI, Gladia, Cartesia, Cloudflare Workers AI, Together AI, xAI, Smallest AI, Wispr Flow, Inworld, Gradium, Modulate, Alebex, NVIDIA Speech NIM, Amazon Bedrock, Nari Labs, pyannoteAI, Cohere, AquaVoice and Custom.

In **Intelligence**, it lists OpenAI, Anthropic, Google Gemini, OpenRouter, Venice, Moonshot AI, Z.AI, DeepSeek, Alibaba Cloud Model Studio, SiliconFlow, Amazon Bedrock, Azure OpenAI, Google Vertex AI, Azure AI Foundry, Groq, Ollama, xAI, Mistral, Meta Muse, Together AI, Cohere, Fireworks AI, Cloudflare Workers AI, Cerebras, LM Studio, Unsloth and Custom.

## Signing in is optional

Takeaway is also a provider under **Model being used** on both pages. Sign in to use it for cloud transcription and AI models. In **Intelligence**, the Takeaway provider also needs a plan. With this provider, your audio and transcripts go to our servers and to the speech and AI providers we use.

1. Open **Settings** and choose **Account**.
2. Select **Get started**. Your browser opens.
3. Sign in, then press Allow to come back to Takeaway.

After **Sign out**, you need to sign in again to use cloud transcription and AI models. See [Privacy](privacy.md).
