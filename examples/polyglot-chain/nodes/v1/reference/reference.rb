def execute(input, _ctx)
  initials = input["customer"].split.map { |word| word[0].upcase }.join
  { "reference" => "#{initials}-#{input["totalCents"]}" }
end
