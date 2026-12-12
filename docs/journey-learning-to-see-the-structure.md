---
layout: site-doc
title: "Learning to see the structure"
description: "Building the Browser, looking at module dependencies, and teaching agents to look again."
article_class: journey
blog_order: 4
---

[Blog](blog.html) / The Unfolding of Remuda · Part 4 of 5
{:.journey-byline}

# Learning to see the structure

Jeongsoo Park · [한국어 원문](https://wiki.wooridle.net/TheUnfoldingOfRemuda){: lang="ko"}
{:.journey-byline}

## Other people were finding similar answers

When I saw Herdr and later tools such as Orca, I recognized pieces of the problem right away. I wondered whether I’d spent months building something somebody else had already made. I eventually tried Herdr. The resemblance was real, and I still found myself reaching for the tool that fit the way I’d come to work.

That was a useful encounter with an idea from Christopher Alexander’s *Notes on the Synthesis of Form*. How well a form works depends on its context. My context included several computers, different agents, documents I wanted to review, and the habit of altering the tools I used.

## What I wanted to do on a phone

I considered building a better Matrix client. Then I made a list of what I wanted to do. I wanted to visit a session, see its terminal if necessary, and open the HTML or image it had made. I already had sessions, a cluster, and Drive. The Remuda Browser brought them into the three-pane arrangement I’d used in Emacs.

On a phone I mostly wanted to ask what had happened or see a result. I kept the terminal for the times I needed commands and their output. For conversation, I wanted agents to compose a message with what they had found, what was still open, and what they needed from me. The Inbox gave that message somewhere to go.

## What the build times were telling me

While I was working on the Browser, I kept paying for builds of code that belonged to the daemon. I wanted to know how the two had become so entangled. I borrowed a technique from social network analysis and had agents draw the module dependencies, then cluster them into a dendrogram. I could see which modules already formed groups and which dependencies crossed the boundaries I expected.

Following the graphs alone got me part of the way. We also drew the architecture we wanted, then used the two pictures to decide where to make a small change. Neither picture could tell me whether a dependency was actually necessary. For that I had to go back to the code and the way the pieces were used.

## Getting an agent to look again

I’d used a similar approach in coaching. Describe what’s happening now, describe what you’re trying to make possible, and see what changes when you bring them together. I asked the agents to render their work, look at the result, and revise it. I did the same myself. After one change, the next useful boundary could be easier to see, and sometimes we redrew the target.

Alexander’s writing had made me curious about the relationship between beauty and function. A diagram could look orderly simply because of its layout. I wanted a picture that helped us ask better questions about the real structure, and a way to check the answers after we changed it.

- [Previous · Across boundaries](journey-across-boundaries.html)
- [Next · The unfolding](journey-the-unfolding.html)
