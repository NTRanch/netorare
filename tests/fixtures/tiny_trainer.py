#!/usr/bin/env python3
"""Tiny fixture trainer for the netorare fine-tune
track's planted control.

Trains a real (if tiny) next-character model on the
text files of a dataset directory and writes the
trained weights as a safetensors artefact. It exists
so the track's end-to-end control — ingest, dataset
verification, device wait, adapter run, gates,
registration, provenance — runs against a genuine
training step rather than a stub that copies a file.

Usage: tiny_trainer.py --dataset DIR --out DIR
"""

import argparse
import os
import sys


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--dataset", required=True)
    parser.add_argument("--out", required=True)
    args = parser.parse_args()

    import torch
    from safetensors.torch import save_file

    torch.manual_seed(0)
    texts = []
    for name in sorted(os.listdir(args.dataset)):
        if name.endswith(".txt"):
            with open(os.path.join(args.dataset, name), encoding="utf-8") as handle:
                texts.append(handle.read())
    if not texts:
        print("fixture trainer: dataset has no .txt files", file=sys.stderr)
        return 1
    corpus = "\n".join(texts)
    chars = sorted(set(corpus))
    stoi = {ch: i for i, ch in enumerate(chars)}
    data = torch.tensor([stoi[ch] for ch in corpus], dtype=torch.long)
    if len(data) < 16:
        print("fixture trainer: corpus too small", file=sys.stderr)
        return 1

    vocab = len(chars)
    embed = torch.nn.Embedding(vocab, 32)
    head = torch.nn.Linear(32, vocab)
    opt = torch.optim.AdamW(list(embed.parameters()) + list(head.parameters()), lr=0.05)
    loss_fn = torch.nn.CrossEntropyLoss()
    xs, ys = data[:-1], data[1:]
    first_loss = None
    loss = None
    for _step in range(60):
        opt.zero_grad()
        logits = head(embed(xs))
        loss = loss_fn(logits, ys)
        loss.backward()
        opt.step()
        if first_loss is None:
            first_loss = float(loss)
    print(f"fixture trainer: loss {first_loss:.4f} -> {float(loss):.4f} over 60 steps")

    os.makedirs(args.out, exist_ok=True)
    save_file(
        {
            "embed.weight": embed.weight.detach().contiguous(),
            "head.weight": head.weight.detach().contiguous(),
            "head.bias": head.bias.detach().contiguous(),
        },
        os.path.join(args.out, "model.safetensors"),
        metadata={"format": "pt", "fixture": "netorare-tiny-trainer"},
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
