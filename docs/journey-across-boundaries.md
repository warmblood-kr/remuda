---
layout: site-doc
title: "Across boundaries"
description: "From Matrix and a switch to Codex to three machines, one session list, and a shared Drive."
article_class: journey
blog_order: 3
---

[Blog](blog.html) / The Unfolding of Remuda · Part 3 of 5
{:.journey-byline}

# Across boundaries

Jeongsoo Park · [한국어 원문](https://wiki.wooridle.net/TheUnfoldingOfRemuda){: lang="ko"}
{:.journey-byline}

## A room I could visit from my phone

I wanted to ask for an update when I was away from my computer. I tried Matrix while I was still running cc-butler on two machines. I could bring both Butlers into the same room and talk with them from my phone.

Remuda already had an Inbox, so the Matrix bridge could carry messages between the messenger and the existing system. That got me through the door. As soon as I wanted to visit the worker directly or review a file it had made, I was back to looking for another way in.

## A migration I hadn’t planned

After an API key theft and a period of abnormal usage, we lost access to the Claude accounts we’d been using. I don’t know precisely how the account decisions were made. I do know that I needed to carry on, and Codex became my primary agent.

Some Butler commands I’d taken for granted were difficult to use from its sandbox. I exposed the operations through MCP and started looking at what each agent could tell me through its own interfaces. We could keep much of the work going because the code and many of the outputs were already in files and Git repositories. Later I used OpenCode alongside Claude Code and Codex. I wanted to be able to change agents and take my working environment with me.

## Three computers and one session list

Once the multiplexer could keep up, the agents themselves began to stretch the machine it ran on. I had computers I could put to work, so I started doing that over SSH. Soon I was hopping between machines to find the right session. It felt like the problem I’d had before I put a session list in Emacs.

I connected the Remuda instances into a cluster. By October 13 I could see sessions from three computers in one list. The work still ran on its own host, but I had somewhere to look for it without first remembering which machine I’d used.

## Where should the decisions live?

At first, one Butler per computer made sense. Once sessions could reach peers across the cluster, I could imagine a lead on one machine coordinating workers on two others. I could also keep teams local and let them work independently.

The machine owns the process and its terminal. The team describes who works together and who makes decisions. I’d never needed to separate those ideas while everything ran on a single laptop. The cluster made the difference visible.

## I went looking for a file

When an agent produced a document on another machine, I’d SSH into it to read the file. Remuda’s nodes were already connected, so I built a shared virtual file store on top of the cluster. It became Drive. An artifact could have a Remuda address I could use from another node.

Later, with several kinds of agents in use, I grew tired of installing the same guides in several places. I realized I already had somewhere to put the shared text and resources. Drive had grown out of a need to share outputs, and it could now also share instructions for how to work. It reminded me of Ward Cunningham’s wiki. Pages, links, and backlinks can do the job of a category system when you use them together.

- [Previous · A new canvas](journey-a-new-canvas.html)
- [Next · Learning to see the structure](journey-learning-to-see-the-structure.html)
