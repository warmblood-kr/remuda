---
layout: site-doc
title: "The unfolding"
description: "How Inbox replies became chat, and what Christopher Alexander helped me see in the result."
article_class: journey
blog_order: 5
---

[Blog](blog.html) / The Unfolding of Remuda · Part 5 of 5
{:.journey-byline}

# The unfolding

Jeongsoo Park · [Original in Korean](https://wiki.wooridle.net/TheUnfoldingOfRemuda)
{:.journey-byline}

- [19. Making Chat Without Building a Chat System](#chapter-19)
- [20. The Experience of Watching Software Grow](#chapter-20)

## 19. Making Chat Without Building a Chat System
{: #chapter-19}

*A tree is not enough*

At some point while building Remuda Browser, I noticed a change. The features I wanted to add no longer called for changes to the daemon.

I could get what I needed by changing the Browser alone. I could leave the daemon running as it was.

### The foundation had matured

When I started Remuda, I’d try to make a feature and find there was no primitive for it. I’d make the primitive, expose it to Lua, build the library I needed, and then make the feature.

Now I’d think about what I needed and look through the features I had. The pieces were already there.

Oh, I could put these together. I had several moments like that.

I could add some features without building a new layer underneath. Much of what still bothered me was how I saw and reached what was already there.

I took it as a sign that the foundation was maturing.

### What I found when I went to build chat

When I started thinking about a chat mode in Remuda, I found it already had the pieces.

The Inbox was there, and its messages were structured like email. They had a sender and recipients. They could say who was addressed directly and who was copied. A message had an ID and could reply to a previous message. Follow the replies and you had a thread.

Couldn’t I just show that in a messenger? I didn’t need another message format.

So I made an interface that showed the existing Inbox as chat. It worked.

There was one message structure and two ways to look at it. There was no second system to keep in sync.

The screen still took work. I had to decide how to list threads, how to reply while reading a message, and how it should work on a phone and a computer. What changed was how much I needed to build.

I could use the existing virtual drive and document browser to show documents and images during a conversation. I’d made them to see what an agent had produced on another computer. Now they helped with chat too.

<figure class="product-figure journey-figure journey-diagram">
  <a href="{{ '/assets/journey/19-1.svg' | relative_url }}"><img src="{{ '/assets/journey/19-1.svg' | relative_url }}" width="650" height="328" alt="One Inbox, several conversation views" loading="lazy"></a>
  <figcaption>One Inbox, several conversation views</figcaption>
</figure>

<figure class="product-figure journey-figure">
  <a href="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-dec07-centers.png"><img src="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-dec07-centers.png" alt="December 7, 2026. The Inbox and the virtual drive meet in conversation mode." loading="lazy"></a>
  <figcaption>December 7, 2026. The Inbox and the virtual drive meet in conversation mode.</figcaption>
</figure>

### A room full of sessions again

Once I had the GUI and chat, I began visiting sessions myself to give them work.

I still liked what I’d had in Matrix with the Butlers in one room. I wanted to keep talking with them and be able to talk directly with other sessions too.

Wouldn’t it be nice to put any group of sessions in a room together? Come to think of it, you can already send an email to several people. Address it to several recipients, CC someone else, then reply all. Render that as chat and you have a group conversation. So I made group chat. The December 8 Git history shows the change that let me start a group conversation from the chat interface.

### I want to hear from the DRI

I’d seen the tension between talking to a worker and managing the work as a whole in cc-butler. If I gave a worker a direction myself, Butler sometimes stepped aside because it thought I was in charge and it shouldn’t get in the way. I asked it to stay involved, take what I said into account, and keep leading the work.

I wanted to talk to whoever was responsible while the person managing the work could hear it and keep looking after the whole thing. Speaking directly to a worker didn’t transfer the entire task back to me.

Suppose a team is in the middle of a job.

I ask the lead how it’s going. The lead asks the member. The member replies to the lead, who passes the answer on to me.

Sometimes that’s what you need. Sometimes I’d rather hear from the one actually doing the work. It reminds me of the importance Steve Jobs placed on having a DRI, a directly responsible individual. What if the lead, the member responsible, and I were in the same room? I could ask the person closest to the work. The lead could hear the answer and get involved if needed.

The organization could stay the way it was. We could change who was in the conversation.

### A City Is Not a Tree

In *A City Is Not a Tree*, Christopher Alexander contrasts the tree and the semilattice.

A tree arranges its parts in a hierarchy. The activities that take place in a real city often overlap in ways the hierarchy doesn’t capture.

One example he gives is a traffic light and a newspaper stand at an intersection.

People waiting for the light look at newspapers and sometimes buy one. The system of traffic and the system of selling papers overlap in the same place. The intersection serves several purposes, and their interaction gives the place its structure.

Remuda’s organization is a tree. The conversations that happen as people work can go beyond it.

A session can take part in several conversations. Sessions from different teams can gather in one room. A user, a lead, and a member can talk together. The tree can still express who directs or delegates work, while conversations overlap wherever they need to.

In a tree, if two groups overlap, one is contained in the other. In collaboration two groups can share some people without either group containing the other. With the tree already in place, I could try building some other relationships on top of it.

<figure class="product-figure journey-figure journey-diagram">
  <a href="{{ '/assets/journey/19-2.svg' | relative_url }}"><img src="{{ '/assets/journey/19-2.svg' | relative_url }}" width="740" height="440" alt="The chain of command and overlapping collaboration groups" loading="lazy"></a>
  <figcaption>The chain of command and overlapping collaboration groups</figcaption>
</figure>

<figure class="product-figure journey-figure">
  <a href="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-diagram-19.png"><img src="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-diagram-19.png" alt="In the original diagram, solid lines show who directs the work. Dashed lines show who can come together to discuss a particular task." loading="lazy"></a>
  <figcaption>In the original diagram, solid lines show who directs the work. Dashed lines show who can come together to discuss a particular task.</figcaption>
</figure>

I’d made group chats. I still had to learn how to use them to work together.

I’d need to use them seriously and try different things.

Some matters will be good to discuss with the Butlers. Some will be better to take straight to the agent doing the work. Sometimes it may be best to bring several of the agents involved into one room.

More tools for managing agents are appearing. I want to keep exploring what happens when I can bring any of my sessions together to collaborate this way.

If I make good use of it, I may see possibilities I can’t see yet.

## 20. The Experience of Watching Software Grow
{: #chapter-20}

*The Unfolding of Remuda*

Building Remuda was a fascinating and memorable experience for me.

I never planned what it would become. In 2025 I started using Claude Code. I felt I was wasting my Max subscription, so I opened several sessions. I went from tmux to Emacs, then saw cmux and made a session list. I thought an AI might be able to do the typing I was doing in other sessions, and I made Butler.

I kept making things that way, one at a time. That’s how Remuda came to be.

### Using what you have

Looking back, I found out what to build next mostly by using what was already there.

With one session, I wouldn’t have felt the need for a session list. Without using Butler, I wouldn’t have found its management bottleneck. Without running Emacs around the clock, I wouldn’t have thought I needed a standalone environment. I only considered a cluster once I was making good use of a computer’s resources. Until I had a cluster, the problem of sharing work across computers hadn’t mattered much to me.

I think the important thing was to make full use of what I had.

When I did, I’d see a limit. Once I’d dealt with it, I could see other things I hadn’t seen before.

### A new canvas

Some of what changed came from starting over.

When I hit the limits of Emacs and decided to build Remuda, I got a new canvas. I could take what I’d learned from cc-butler and choose a different structure. The tree and the Inbox came out differently.

I also wanted to bring along Emacs’s live image environment, where I could change the program from within the running environment and use the change right away. Making the basic operations in Rust and putting Lua on top gave me somewhere to keep adding things I needed after I’d moved Butler over.

<figure class="product-figure journey-figure">
  <a href="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-19-lua.png"><img src="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-19-lua.png" alt="Notes from September 22, 2026, and Remuda on September 29, when I was finding my way with Rust and Lua." loading="lazy"></a>
  <figcaption>Notes from September 22, 2026, and Remuda on September 29, when I was finding my way with Rust and Lua.</figcaption>
</figure>

It matters to have that opportunity from time to time.

If a system is working, I can keep using it. When I get the chance to start another project or build something in a new setting, I can use what the old system taught me.

### A core that runs through it all

One of the things that delighted me was seeing a structure find another role later on.

I’d built the tree to organize Butler and its workers. It became a place to experiment with how I organized teams and where I put the more capable models. The Inbox carried messages between agents and went on to support chat and group conversations. Drive gave me a place to share the work from several computers, then a place to share skills and guides.

I could use the structures that were there when I needed a new feature.

I like designing this way. It’s part of why I liked Ward Cunningham’s wiki, and why I liked Unix and Lisp. I like building a core that can serve different purposes and combining its parts into things I can use.

Take pages, links, and backlinks. To make a category, you can link to a page for that category, then see which pages link back to it. A feature that looks separate from the outside can be made from pieces you already have.

### Centers that strengthen one another

I’ve been reading Christopher Alexander for a long time.

In *A City Is Not a Tree*, he describes the way a city gets its structure from activities that overlap.

In *The Nature of Order*, he describes centers that strengthen each other, and new centers that come into view within an existing whole as it develops.

I think I got a small taste of that while building Remuda.

I built an Inbox, then replies, then a cluster. Each came from a need of its own. When they met, I could chat with agents across the cluster and start conversations with several sessions. Drive had a similar story. I’d made a way to share the work across the cluster, and it became a way to share skills.

A structure could take on a new role and become more closely connected to the other structures in the process.

<figure class="product-figure journey-figure journey-diagram">
  <a href="{{ '/assets/journey/20-1.svg' | relative_url }}"><img src="{{ '/assets/journey/20-1.svg' | relative_url }}" width="660" height="620" alt="How the session tree, Inbox, and Drive reinforce one another" loading="lazy"></a>
  <figcaption>How the session tree, Inbox, and Drive reinforce one another</figcaption>
</figure>

<figure class="product-figure journey-figure">
  <a href="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-diagram-20.png"><img src="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-diagram-20.png" alt="The original diagram traces how the Inbox, replies, and the cluster support conversation, and how Drive supports sharing documents and skills. Conversation and document viewing come together when we talk about a result." loading="lazy"></a>
  <figcaption>The original diagram traces how the Inbox, replies, and the cluster support conversation, and how Drive supports sharing documents and skills. Conversation and document viewing come together when we talk about a result.</figcaption>
</figure>

<figure class="product-figure journey-figure">
  <a href="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-dec07-centers.png"><img src="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-dec07-centers.png" alt="December 7, 2026. Conversation mode and the Document Browser." loading="lazy"></a>
  <figcaption>December 7, 2026. Conversation mode and the Document Browser.</figcaption>
</figure>

### Becoming more distinct and more connected

The parts also became clearer in what they did.

The daemon and Browser took on distinct roles. I learned to distinguish the boundary of a physical node from where intelligence could act. I separated doing work in a terminal from having a conversation through messages. Each part could then relate to the others in more ways.

Giving the parts clearer jobs gave the whole thing more possibilities.

At some point I could add features without touching the daemon. I could combine the primitives that were there and present them in another way.

That was when I felt the foundation was maturing.

### My own experience was coming together too

When I refactored Remuda’s architecture, I reached for methods I’d used in social network analysis.

I drew dependency graphs, looked at dendrograms, and tried to see the structure. I also brought in something I’d used in coaching, bringing the As-Is and To-Be together. I helped the AI look at what a good structure might be and asked it to observe and assess what it had changed.

Working through that brought me back to things I’d thought about when reading Alexander on function and beauty.

Things I’d done and thought about in different fields came together in this work. In that sense, Remuda was only part of what was growing. The experience I’d accumulated was coming together in a new context and finding uses of its own.

It was the same with making skills for working with agents. Sometimes I wrote down something I already knew how to do. Sometimes a difficulty in the work suggested a way of doing it that I could use elsewhere, and I gave it a name. Making a skill felt like pattern mining. Once I had a name, I could ask for something in a few words that had previously taken me several sentences to explain. I could put that vocabulary together to ask for more complicated work.

Driver Relay was one of those terms. I separated the Navigator, who kept track of the overall goal and the current state, from the Driver, who would do one short stretch and bring back what it found. I could check the result of each leg and give the next Driver the context it needed, instead of asking the same agent to do everything for as long as it took.

In Living Process Plan, I used the same approach to look for centers the current situation hadn’t quite revealed. After one change, another agent would look at the new situation again. The steps came from what each agent found there, with room for the eventual shape to change. I also used the term *structure-preserving transformation* for making a change while looking after the purpose and relationships of what was already there.

<figure class="product-figure journey-figure journey-diagram">
  <a href="{{ '/assets/journey/20-2.svg' | relative_url }}"><img src="{{ '/assets/journey/20-2.svg' | relative_url }}" width="896" height="622" alt="Driver Relay and Living Process Plan" loading="lazy"></a>
  <figcaption>Driver Relay and Living Process Plan</figcaption>
</figure>

<figure class="product-figure journey-figure">
  <a href="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-nov26-driver.png"><img src="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-nov26-driver.png" alt="November 26, 2026. The Driver Relay skill open in the Document Browser." loading="lazy"></a>
  <figcaption>November 26, 2026. The Driver Relay skill open in the Document Browser.</figcaption>
</figure>

A skill could be a text file on the shared drive. With the sessions, messages, and drive I already had, I could develop new ways to work without writing a new feature. I’d started by combining parts of a program. Now I could combine ways of working and thinking with agents.

### What it meant to make it on my own

A lot of similar software appeared while I was building Remuda. Some people had asked similar questions and made similar technical choices. Some had taken investment and put together teams. Sometimes I wondered if I’d wasted my time, or wished I’d gone public sooner.

I also found it remarkable that other people were thinking about the same problems.

Once I’d tried some of the other tools, I still thought the one I’d made fit my own environment well.

I’m the only person developing Remuda. I’ve had help from several coding agents in writing the code. I also have other products to develop and other work to do at the company.

In the middle of all that, I made a tool I needed. I used it to do my other work, and I went back and improved it.

That process has meant a great deal to me.

### The unfolding

I’d been reading Alexander for years. I started making Remuda because there was something I needed.

I made what I needed, used it, ran into a new problem, and made something else. In the course of doing that, I think I came to understand a little more of what Alexander had been talking about.

Making software can be a matter of assembling pieces according to a blueprint. It can also mean looking at the whole you have, finding what’s missing or what it could be, and strengthening what you find there.

There was trial and error. Things failed. I had to start over sometimes. Those experiences gave me something to work with at the next step.

Remuda is still growing. I’ve just made group chat, and I’m thinking about what I can do with it. Once I’ve used it for a while, something else may come into view.

That’s why I called this account *The Unfolding of Remuda*.

The experience of watching software grow.

And the experience of changing along with the software you make and use.

- [Previous · Learning to see the structure](journey-learning-to-see-the-structure.html)
