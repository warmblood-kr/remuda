Feature: Recover a managed agent without losing its Remuda session
  An operator can stop a managed agent and later continue its saved conversation
  from the same Remuda session, including the session's Butler mailbox.

  Scenario: Stop and resume the selected managed agent
    Given a managed agent has a verified provider conversation and a Remuda session ID
    And the operator has selected that exact session execution in Browser
    When the operator confirms Stop Agent
    Then the session stays in the catalog with the same ID and a stopped status
    And the prior execution cannot accept input
    When the operator selects Resume Agent
    Then the replacement opens the exact saved provider conversation
    And Browser follows the same Remuda session and Butler mailbox
    And the replacement has a fresh execution ID
    And previously sent messages are not replayed

  Scenario: A node reload interrupts recovery
    Given the node recorded an explicit stop intent for one exact execution
    When the node reloads before that execution has stopped
    Then Resume Agent cannot start another agent while the earlier execution may still be running
    When the node confirms the earlier execution exited
    Then the persisted session is available for resume
    And concurrent requests cannot start two replacements

  Scenario: A client holds a stale execution
    Given a Browser or Butler sender still holds an input request for the prior execution
    When the selected session has resumed with another execution ID
    Then the stale request cannot type into the replacement
    And an unconfirmed prior delivery is never submitted again during recovery

  Scenario: The provider conversation cannot be verified
    Given the selected agent has no verified saved conversation
    When the operator asks to stop it for recovery
    Then the recovery action explains why the agent cannot be recovered
    And the existing session continues without a new conversation

  Scenario: Ordinary close retains its established behavior
    Given a running session has no explicit recovery intent
    When the operator closes the session
    Then the session is removed and its name becomes available
